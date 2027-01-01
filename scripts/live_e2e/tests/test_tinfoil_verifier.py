import base64
import contextlib
import hashlib
import io
import json
import threading
import unittest
from dataclasses import replace
from datetime import datetime, timedelta, timezone
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import call, patch

from sigstore.verify import Verifier
from tinfoil import AttestationError, ConfigurationError, NetworkError
from tinfoil.verifier import (
    ConfigVerification,
    CryptoMaterialItem,
    ExpectedSEVSNP,
    SEVSNP,
    Step,
    VerifiedFacts,
)

from scripts.provider_verifier.tinfoil import router_config_facts, verify_tinfoil

ROUTER = "tinfoilsh/confidential-model-router"
SPKI = "de" * 32
LAUNCH = bytes.fromhex("aa" * 48)
RELEASE = VerifiedFacts(
    config_repo=ROUTER,
    freshness_expires_at=datetime.now(timezone.utc) + timedelta(hours=1),
    code_digest="ab" * 32,
    code_tag="v1.2.3",
    code_measurement=ExpectedSEVSNP(LAUNCH),
    enclave_measurement=SEVSNP(LAUNCH),
    crypto_material=(CryptoMaterialItem("tls", "https://tinfoil.sh/key/spki-fp-sha256/v1", SPKI),),
)


def document(config: dict, spki: str = SPKI, include_bytes: bool = True) -> tuple[bytes, str]:
    raw = json.dumps(config).encode()
    data = {"config_base64": base64.b64encode(raw).decode()} if include_bytes else {}
    keys = json.dumps({"items": [{"id": "tls", "data": spki}]}).encode()
    envelope = {
        "crypto_material": base64.b64encode(keys).decode(),
        "collateral": [{"id": "tinfoil-config", "data": data}],
    }
    return json.dumps(envelope).encode(), "sha256:" + hashlib.sha256(raw).hexdigest()


async def run_verifier(facts, pins=(), raw=b"", error=None):
    request = {
        "url_origin": "https://router.example",
        "provider_options": {f"tinfoil_accepted_subject:{pin}": "true" for pin in pins},
    }
    report = SimpleNamespace(verified_facts=facts, steps=(Step("quote", "passed"),))
    output = io.StringIO()
    with (
        patch(
            "scripts.provider_verifier.tinfoil._verify",
            return_value=(report, raw),
            side_effect=error,
        ),
        contextlib.redirect_stdout(output),
    ):
        await verify_tinfoil(request)
    return json.loads(output.getvalue())


def signed_release():
    # Public code collateral from inference.tinfoil.sh, 2026-12-21 PST.
    path = Path(__file__).parent / "fixtures" / "tinfoil-router-v0.0.193.sigstore.json"
    data = {"sigstore_bundle": json.loads(path.read_bytes())}
    raw = json.dumps({"collateral": [{"id": "code", "data": data}]}).encode()
    launch = bytes.fromhex(
        "3f06cc930718c35a1cb161841a35d85aab02778d0126c577dddd1b98e70a1d07"
        "6991db84c5414f6c62a355f3f12320b0"
    )
    release = replace(
        RELEASE,
        code_tag="v0.0.193",
        code_digest="6b25ed9c0d992f7f61a825a50c1b122573bfebf96aad26e457f2816409ea5792",
        code_measurement=ExpectedSEVSNP(launch),
        enclave_measurement=SEVSNP(launch),
    )
    return release, raw


class TinfoilVerifierTests(unittest.IsolatedAsyncioTestCase):
    async def test_stalled_trust_refresh_preserves_verified_binding(self):
        release, raw = signed_release()
        resume = threading.Event()
        workers = []

        def stalled_refresh():
            workers.append(threading.current_thread())
            resume.wait(5)
            raise OSError("refresh stopped")

        try:
            with (
                patch("scripts.provider_verifier.tinfoil.trust_root_verifier", stalled_refresh),
                patch("scripts.provider_verifier.tinfoil.ROUTER_FACTS_TIMEOUT_SECONDS", 0.2),
            ):
                result = await run_verifier(release, raw=raw)
            self.assertEqual(len(workers), 1)
            self.assertTrue(workers[0].daemon)
            self.assertTrue(workers[0].is_alive())
            self.assertEqual(result["result"], "verified")
            self.assertEqual(result["channel_bindings"][0]["spki_sha256"], SPKI)
            self.assertIn("timed out", result["warning"])
            self.assertNotIn("router_gpus", result["provider_claims"])
            self.assertNotIn("router_debug", result["provider_claims"])
        finally:
            resume.set()
            for worker in workers:
                worker.join(timeout=1)

    async def test_signed_router_release_facts(self):
        release, raw = signed_release()
        local = Verifier.production(offline=True)
        with patch.object(Verifier, "production", return_value=local) as production:
            result = await run_verifier(release, raw=raw)
        production.assert_called_once_with(offline=False)
        self.assertNotIn("warning", result)
        self.assertEqual(result["provider_claims"]["router_gpus"], 0)
        self.assertIs(result["provider_claims"]["router_debug"], False)
        self.assertEqual(result["freshness_expires_at"], int(release.freshness_expires_at.timestamp()))
        with patch.object(Verifier, "production", side_effect=[OSError("offline"), local]) as production:
            fallback = await run_verifier(release, raw=raw)
        self.assertEqual(production.call_args_list, [call(offline=False), call(offline=True)])
        self.assertEqual(fallback["provider_claims"], result["provider_claims"])

        warning = io.StringIO()
        with (
            patch.object(Verifier, "production", side_effect=OSError("no trust root")),
            contextlib.redirect_stderr(warning),
        ):
            unavailable = await run_verifier(release, raw=raw)
        self.assertEqual(unavailable["result"], "verified")
        self.assertNotIn("router_gpus", unavailable["provider_claims"])
        self.assertNotIn("router_debug", unavailable["provider_claims"])
        self.assertIn("router config facts unavailable: no trust root", unavailable["warning"])
        self.assertIn(unavailable["warning"], warning.getvalue())

        for change in (
            {"code_digest": "ff" * 32},
            {"code_tag": "v0.0.192"},
            {"config_repo": "other/confidential-model-router"},
            {"code_measurement": ExpectedSEVSNP(LAUNCH)},
        ):
            with self.subTest(change=change), patch.object(Verifier, "production", return_value=local):
                result = await run_verifier(replace(release, **change), raw=raw)
                self.assertEqual(result["result"], "verified")
                self.assertNotIn("router_gpus", result["provider_claims"])
                self.assertNotIn("router_debug", result["provider_claims"])

    async def test_expired_facts_are_rejected_before_emitting_a_binding(self):
        expired = replace(RELEASE, freshness_expires_at=datetime.now(timezone.utc))
        result = await run_verifier(expired)
        self.assertEqual(result["result"], "failed")
        self.assertNotIn("channel_bindings", result)

    async def test_release_and_config_pins_are_disjoint(self):
        raw, digest = document({"containers": [{"name": "router"}]})
        config = ConfigVerification(
            source="endorsement",
            name=f"/{ROUTER}/r1",
            digest=digest.removeprefix("sha256:"),
            registry_id="registry",
        )
        runtime = replace(RELEASE, config_repo="tinfoilsh/cvmimage", config=config)
        release_pin = "tinfoil-release:sha256:" + RELEASE.code_digest
        config_pin = "tinfoil-config:" + digest
        for facts, pin, wrong in (
            (RELEASE, release_pin, "tinfoil-config:sha256:" + RELEASE.code_digest),
            (runtime, config_pin, "tinfoil-release:" + digest),
        ):
            for pins in ([], [pin], [release_pin, config_pin]):
                result = await run_verifier(facts, pins, raw)
                self.assertEqual(result["result"], "verified")
                self.assertEqual(result["attested_scope"], "router")
                self.assertEqual(result["channel_bindings"][0]["spki_sha256"], SPKI)
                claims = result["provider_claims"]
                self.assertEqual(claims["verification_steps"], {"quote": "passed"})
                evidence = json.loads(base64.b64decode(result["evidence"]["data"].split(",", 1)[1]))
                if facts.config is None:
                    self.assertEqual(claims["release_tag"], "v1.2.3")
                    self.assertEqual(evidence["release_digest"], RELEASE.code_digest)
                    self.assertNotIn("router_gpus", claims)
                    self.assertNotIn("router_debug", claims)
                else:
                    self.assertEqual(claims["attestation_format"], "v3")
                    self.assertEqual(claims["config_digest"], digest)
                    self.assertEqual(claims["config_project"], config.name)
                    self.assertEqual(claims["runtime_repo"], runtime.config_repo)
                    self.assertEqual(claims["runtime_digest"], runtime.code_digest)
                    self.assertEqual(claims["router_gpus"], 0)
                    self.assertIs(claims["router_debug"], False)
                    for key in ("release_digest", "release_tag", "config_repo"):
                        self.assertNotIn(key, claims)
                        self.assertNotIn(key, evidence)
            for bad in (wrong, pin[:-2] + "00", "tinfoil-config:sha256:" + runtime.code_digest):
                result = await run_verifier(facts, [bad], raw)
                self.assertEqual(result["failure"], "provenance_not_accepted")
                self.assertNotIn("channel_bindings", result)
                self.assertNotIn("provider_claims", result)

    async def test_unavailable_or_swapped_config_omits_both_facts(self):
        config = {"containers": [{"name": "router"}]}
        _, digest = document(config)
        facts = replace(RELEASE, config=ConfigVerification(source="endorsement", digest=digest))
        for raw, _ in (
            document(config, include_bytes=False),
            document(config, spki="ff" * 32),
            document({**config, "gpus": 1}),
        ):
            result = await run_verifier(facts, ["tinfoil-config:" + digest], raw)
            self.assertEqual(result["result"], "verified")
            self.assertNotIn("router_gpus", result["provider_claims"])
            self.assertNotIn("router_debug", result["provider_claims"])

    async def test_rejections(self):
        for error in (NetworkError("offline"), ConfigurationError("pin"), AttestationError("quote")):
            result = await run_verifier(None, error=error)
            self.assertEqual(result["result"], "failed")
            if isinstance(error, NetworkError):
                self.assertEqual(result["failure"], "evidence_unavailable")
        result = await run_verifier(replace(RELEASE, crypto_material=()))
        self.assertEqual(result["failure"], "no_channel_binding")
        result = await run_verifier(
            replace(RELEASE, code_digest=""), ["tinfoil-release:sha256:" + "ab" * 32]
        )
        self.assertEqual(result["failure"], "provenance_not_accepted")


class RouterConfigFactsTests(unittest.TestCase):
    def test_gpu_count(self):
        for count in (0, 8):
            raw, digest = document({"containers": [{}], "gpus": count})
            self.assertEqual(router_config_facts(raw, digest, SPKI)["router_gpus"], count)
        raw, digest = document({"containers": [{}], "gpus": True})
        with self.assertRaises(ValueError):
            router_config_facts(raw, digest, SPKI)

    def test_rejects_invalid_command(self):
        raw, digest = document({"containers": [{"command": "--debug"}]})
        with self.assertRaises(ValueError):
            router_config_facts(raw, digest, SPKI)

    def test_debug_settings(self):
        for container, debug in (
            ({"env": [{"DEBUG": "false"}]}, False),
            ({"env": [{"DEBUG": 0}]}, False),
            ({"env": [{"DEBUG": "true"}]}, True),
            ({"env": [{"DEBUG": 1}]}, True),
            ({"env": ["DEBUG"]}, True),
            ({"secrets": ["DEBUG"]}, True),
            ({"command": ["--debug"]}, True),
            ({"command": ["-debug=false"]}, True),
            ({"entrypoint": ["./proxy", "--debug"]}, True),
            ({"command": ["--verbose"]}, False),
        ):
            with self.subTest(container=container):
                raw, digest = document({"containers": [{}, container]})
                self.assertIs(router_config_facts(raw, digest, SPKI)["router_debug"], debug)


if __name__ == "__main__":
    unittest.main()
