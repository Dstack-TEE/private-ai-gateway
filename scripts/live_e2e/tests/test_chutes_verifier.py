import base64
import contextlib
import datetime
import hashlib
import io
import json
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import jwt
import requests
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, padding, rsa
from cryptography.x509.oid import NameOID

from scripts.provider_verifier import chutes

NONCE = "aa" * 32
# One GPU's SPDM report per mode, recorded from live Chutes evidence.
REPORTS = json.loads((Path(__file__).parent / "fixtures/chutes_gpu_reports.json").read_text())


def signed_instance(*, quote_key="quote", body_quote=None, nonce=NONCE):
    """Instance evidence signed the way Chutes' attestation proxy signs it."""
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    spki = key.public_key().public_bytes(
        serialization.Encoding.DER, serialization.PublicFormat.SubjectPublicKeyInfo
    )
    # The check reads only report_data (offset 568) from an already verified quote.
    quote = bytes(568) + bytes(32) + hashlib.sha256(spki).digest() + bytes(64)
    quote_b64 = base64.b64encode(quote).decode()
    gpus = [{"arch": "HOPPER", "evidence": REPORTS["ppcie"]}]
    body = json.dumps({
        "evidence": {quote_key: body_quote or quote_b64, "nvtrust_evidence": json.dumps(gpus)},
        "nonce": nonce,
    }).encode()
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "attestation-service")])
    now = datetime.datetime.now(datetime.timezone.utc)
    cert = (
        x509.CertificateBuilder().subject_name(name).issuer_name(name)
        .public_key(key.public_key()).serial_number(1)
        .not_valid_before(now).not_valid_after(now + datetime.timedelta(days=1))
        .sign(key, hashes.SHA256())
    )
    evidence = {
        "quote": quote_b64,
        "certificate": base64.b64encode(cert.public_bytes(serialization.Encoding.DER)).decode(),
        "signature": base64.b64encode(key.sign(body, padding.PKCS1v15(), hashes.SHA256())).decode(),
        "attested_body": base64.b64encode(body).decode(),
    }
    return evidence, quote, gpus


class FetchFailureTests(unittest.IsolatedAsyncioTestCase):
    async def test_evidence_429_and_instances_404_report_evidence_unavailable(self):
        chute_id = "00000000-0000-0000-0000-000000000000"
        api_base = "https://chutes.example"
        evidence_url = f"{api_base}/chutes/{chute_id}/evidence"
        instances_url = f"{api_base}/e2e/instances/{chute_id}"
        bodies = {
            f"{api_base}/servers/tdx/measurements": b"[]",
            evidence_url: b'{"evidence":[]}',
            instances_url: b'{"instances":[]}',
        }

        for failed_url, status in ((evidence_url, 429), (instances_url, 404)):
            with self.subTest(status=status):
                def fetch(url, **_kwargs):
                    response = requests.Response()
                    response.url = url
                    response.status_code = status if url == failed_url else 200
                    response.raw = io.BytesIO(bodies[url])
                    return response

                with (
                    patch("requests.get", side_effect=fetch) as get,
                    contextlib.redirect_stdout(io.StringIO()) as out,
                ):
                    await chutes.verify_chutes({
                        "model_id": chute_id,
                        "provider_options": {
                            "chutes_api_key": "fixture",
                            "chutes_e2ee_api_base": api_base,
                        },
                    })
                result = json.loads(out.getvalue())
                self.assertEqual(result["result"], "failed")
                self.assertEqual(result["failure"], "evidence_unavailable")
                self.assertEqual(get.call_args.args, (failed_url,))


class SignedBodyTests(unittest.TestCase):
    def test_signed_bound_body_yields_its_gpu_evidence(self):
        for quote_key in ("quote", "tdx_quote"):  # both sek8s spellings are live
            with self.subTest(quote_key=quote_key):
                evidence, quote, gpus = signed_instance(quote_key=quote_key)
                self.assertEqual(chutes.chutes_signed_gpu_evidence(evidence, quote, NONCE), gpus)

    def test_tampered_or_unbound_bodies_are_rejected(self):
        evidence, quote, _ = signed_instance()
        bad_signature = dict(evidence, signature=base64.b64encode(bytes(256)).decode())
        wrong_spki = bytearray(quote)
        wrong_spki[600] ^= 1
        other, other_quote, _ = signed_instance(body_quote=base64.b64encode(b"other").decode())
        cases = [
            ("bad signature", bad_signature, quote, NONCE, "signature"),
            ("key not in report_data", evidence, bytes(wrong_spki), NONCE, "report_data"),
            ("body quote differs", other, other_quote, NONCE, "verified quote"),
            ("wrong nonce", evidence, quote, "bb" * 32, "nonce"),
            ("unsigned", {"quote": evidence["quote"]}, quote, NONCE, "no signed"),
        ]
        for case, item, item_quote, nonce, message in cases:
            with self.subTest(case=case), self.assertRaisesRegex(ValueError, message):
                chutes.chutes_signed_gpu_evidence(item, item_quote, nonce)


class GpuModeTests(unittest.TestCase):
    def test_recorded_reports_carry_their_mode(self):
        for mode in ("spt", "mpt", "ppcie"):
            with self.subTest(mode=mode):
                self.assertEqual(chutes.chutes_gpu_cc_mode({"evidence": REPORTS[mode]}), mode)
        mixed = [{"evidence": REPORTS["mpt"]}, {"evidence": REPORTS["ppcie"]}]
        self.assertEqual(chutes.chutes_gpu_fleet_mode(mixed), "mixed")
        truncated = base64.b64encode(base64.b64decode(REPORTS["ppcie"])[:100]).decode()
        self.assertIsNone(chutes.chutes_gpu_fleet_mode([{"evidence": truncated}]))


class FactsTests(unittest.TestCase):
    def test_mode_is_recorded_only_when_nvidia_accepts_the_signed_evidence(self):
        key = ec.generate_private_key(ec.SECP384R1())
        jwk = jwt.algorithms.ECAlgorithm.to_jwk(key.public_key(), as_dict=True)
        signing_keys = {"nvidia-key": jwt.PyJWK.from_dict(jwk | {"kid": "nvidia-key"})}
        token = jwt.encode({
            "iss": chutes.NRAS_ORIGIN, "sub": "NVIDIA-PLATFORM-ATTESTATION",
            "exp": int(time.time()) + 600, "eat_nonce": NONCE,
            "x-nvidia-overall-att-result": True,
        }, key, algorithm="ES384", headers={"kid": "nvidia-key"})
        _, _, gpus = signed_instance()
        passing = SimpleNamespace(status_code=200, json=lambda: [["JWT", token]])
        for response, verified, mode in ((passing, True, "ppcie"), (SimpleNamespace(status_code=503), False, None)):
            with self.subTest(verified=verified), patch("requests.post", return_value=response) as post:
                result = chutes.chutes_verify_gpu(gpus, NONCE, signing_keys)
                self.assertEqual(post.call_args.kwargs["json"]["evidence_list"], gpus)
                self.assertIs(result["gpu_verified"], verified)
                self.assertIs(result["gpu_evidence_signed"], True)
                self.assertIs(result["gpu_evidence_machine_bound"], False)
                self.assertEqual(result["gpu_multi_gpu_mode"], mode)

        unsigned = chutes.chutes_gpu_metadata([{"arch": "HOPPER"}], None)
        self.assertTrue(unsigned["gpu_evidence_present"])
        self.assertFalse(unsigned["gpu_evidence_signed"])
        self.assertIsNone(unsigned["gpu_arch"])
        self.assertIsNone(unsigned["gpu_multi_gpu_mode"])


if __name__ == "__main__":
    unittest.main()
