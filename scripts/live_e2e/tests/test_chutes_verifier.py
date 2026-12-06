import base64
import datetime
import hashlib
import json
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import jwt
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, padding, rsa
from cryptography.x509.oid import NameOID

from scripts.provider_verifier import chutes

FIXTURES = Path(__file__).parent / "fixtures"
QUOTE_REPORT_DATA_OFFSET = 48 + 520


def recorded_instance():
    """A live RTX PRO 6000 instance's evidence and the nonce it was fetched with."""
    recorded = json.loads((FIXTURES / "chutes_instance_evidence.json").read_text())
    evidence = recorded["evidence"]
    return evidence, base64.b64decode(evidence["quote"]), recorded["nonce"]


def synthetic_quote(report_data: bytes) -> bytes:
    # The signed-body check reads only report_data from an already verified quote.
    return bytes(QUOTE_REPORT_DATA_OFFSET) + report_data + bytes(64)


def certificate_for(key) -> x509.Certificate:
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "attestation-service")])
    now = datetime.datetime.now(datetime.timezone.utc)
    return (
        x509.CertificateBuilder()
        .subject_name(name)
        .issuer_name(name)
        .public_key(key.public_key())
        .serial_number(1)
        .not_valid_before(now)
        .not_valid_after(now + datetime.timedelta(days=1))
        .sign(key, hashes.SHA256())
    )


def spki_sha256(key) -> bytes:
    return hashlib.sha256(
        key.public_key().public_bytes(
            serialization.Encoding.DER, serialization.PublicFormat.SubjectPublicKeyInfo
        )
    ).digest()


def signed_instance(
    *, nonce="n" * 64, body_quote=None, gpus=None, quote_key="quote", key=None, body=None
):
    """Instance evidence signed the way Chutes' attestation proxy signs it."""
    key = key or rsa.generate_private_key(public_exponent=65537, key_size=2048)
    quote = synthetic_quote(bytes(32) + spki_sha256(key))
    quote_b64 = base64.b64encode(quote).decode()
    if body is None:
        gpus = [{"arch": "BLACKWELL", "evidence": "AA==", "certificate": "AA=="}] if gpus is None else gpus
        inner = {quote_key: body_quote or quote_b64, "nvtrust_evidence": json.dumps(gpus)}
        body = json.dumps({"evidence": inner, "nonce": nonce}).encode()
    signature = key.sign(body, padding.PKCS1v15(), hashes.SHA256())
    evidence = {
        "quote": quote_b64,
        "certificate": base64.b64encode(
            certificate_for(key).public_bytes(serialization.Encoding.DER)
        ).decode(),
        "signature": base64.b64encode(signature).decode(),
        "attested_body": base64.b64encode(body).decode(),
    }
    return evidence, quote, nonce


def spdm_report(opaque_fields: dict[int, bytes]) -> str:
    """A GPU evidence blob laid out as NVIDIA's verifier parses it."""
    opaque = b"".join(
        field_id.to_bytes(2, "little") + len(value).to_bytes(2, "little") + value
        for field_id, value in opaque_fields.items()
    )
    record = bytes(7)
    response = (
        bytes([0x11, 0x60, 0, 0, 1])
        + len(record).to_bytes(3, "little")
        + record
        + bytes(32)
        + len(opaque).to_bytes(2, "little")
        + opaque
        + bytes(96)
    )
    return base64.b64encode(bytes(37) + response).decode()


def mode_report(flag: int, version: int = 1) -> dict[str, str]:
    return {"evidence": spdm_report({34: version.to_bytes(4, "little"), 36: flag.to_bytes(2, "little")})}


class SignedBodyTests(unittest.TestCase):
    def test_recorded_live_body_verifies_and_yields_its_gpu_evidence(self):
        evidence, quote, nonce = recorded_instance()
        gpus = chutes.chutes_signed_gpu_evidence(evidence, quote, nonce)
        self.assertEqual(len(gpus), 1)
        self.assertEqual(gpus[0]["arch"], "BLACKWELL")
        self.assertEqual(chutes.chutes_gpu_fleet_mode(gpus), "spt")

    def test_bad_signature_is_rejected(self):
        evidence, quote, nonce = recorded_instance()
        signature = bytearray(base64.b64decode(evidence["signature"]))
        signature[0] ^= 1
        evidence["signature"] = base64.b64encode(bytes(signature)).decode()
        with self.assertRaisesRegex(ValueError, "signature"):
            chutes.chutes_signed_gpu_evidence(evidence, quote, nonce)

    def test_changed_body_is_rejected(self):
        evidence, quote, nonce = recorded_instance()
        body = base64.b64decode(evidence["attested_body"]).replace(b'"nonce"', b'"nonc3"')
        evidence["attested_body"] = base64.b64encode(body).decode()
        with self.assertRaisesRegex(ValueError, "signature"):
            chutes.chutes_signed_gpu_evidence(evidence, quote, nonce)

    def test_key_not_in_report_data_is_rejected(self):
        evidence, quote, nonce = recorded_instance()
        wrong = bytearray(quote)
        wrong[QUOTE_REPORT_DATA_OFFSET + 40] ^= 1
        with self.assertRaisesRegex(ValueError, "not bound to report_data"):
            chutes.chutes_signed_gpu_evidence(evidence, bytes(wrong), nonce)

    def test_wrong_nonce_is_rejected(self):
        evidence, quote, nonce = recorded_instance()
        with self.assertRaisesRegex(ValueError, "nonce"):
            chutes.chutes_signed_gpu_evidence(evidence, quote, "00" * 32)

    def test_body_quote_must_be_the_verified_quote(self):
        other = base64.b64encode(b"another quote").decode()
        evidence, quote, nonce = signed_instance(body_quote=other)
        with self.assertRaisesRegex(ValueError, "not the verified quote"):
            chutes.chutes_signed_gpu_evidence(evidence, quote, nonce)

    def test_both_published_quote_field_names_are_read(self):
        for quote_key in ("quote", "tdx_quote"):
            with self.subTest(quote_key=quote_key):
                evidence, quote, nonce = signed_instance(quote_key=quote_key)
                self.assertEqual(len(chutes.chutes_signed_gpu_evidence(evidence, quote, nonce)), 1)

        key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        quote_b64 = base64.b64encode(synthetic_quote(bytes(32) + spki_sha256(key))).decode()
        both = json.dumps({
            "evidence": {"quote": quote_b64, "tdx_quote": quote_b64, "nvtrust_evidence": "[]"},
            "nonce": "n" * 64,
        }).encode()
        evidence, quote, nonce = signed_instance(key=key, body=both)
        with self.assertRaisesRegex(ValueError, "exactly one quote"):
            chutes.chutes_signed_gpu_evidence(evidence, quote, nonce)

    def test_unsigned_or_malformed_evidence_is_rejected(self):
        evidence, quote, nonce = signed_instance()
        for field in ("certificate", "signature", "attested_body"):
            with self.subTest(missing=field):
                unsigned = dict(evidence)
                unsigned.pop(field)
                with self.assertRaisesRegex(ValueError, "no signed attestation body"):
                    chutes.chutes_signed_gpu_evidence(unsigned, quote, nonce)
        for gpus in ({"not": "a list"}, ["not an object"]):
            with self.subTest(gpus=gpus):
                bad, quote, nonce = signed_instance(gpus=gpus)
                with self.assertRaisesRegex(ValueError, "malformed GPU evidence"):
                    chutes.chutes_signed_gpu_evidence(bad, quote, nonce)

    def test_non_rsa_certificate_is_rejected(self):
        evidence, quote, nonce = signed_instance()
        ec_key = ec.generate_private_key(ec.SECP384R1())
        evidence["certificate"] = base64.b64encode(
            certificate_for(ec_key).public_bytes(serialization.Encoding.DER)
        ).decode()
        with self.assertRaisesRegex(ValueError, "not RSA"):
            chutes.chutes_signed_gpu_evidence(evidence, quote, nonce)


class GpuModeTests(unittest.TestCase):
    def test_recorded_reports_carry_each_class_mode(self):
        reports = json.loads((FIXTURES / "chutes_gpu_reports.json").read_text())
        expected = {"b200": "mpt", "b300": "mpt", "h200": "ppcie", "pro_6000": "spt"}
        for gpu_class, mode in expected.items():
            with self.subTest(gpu_class=gpu_class):
                self.assertEqual(chutes.chutes_gpu_cc_mode(reports[gpu_class]), mode)

    def test_feature_flag_values_follow_nvidias_verifier(self):
        for flag, mode in ((0, "spt"), (1, "mpt"), (2, "ppcie")):
            self.assertEqual(chutes.chutes_gpu_cc_mode(mode_report(flag)), mode)
        # Undefined value, a report older than the flag, or no flag: mode unread.
        self.assertIsNone(chutes.chutes_gpu_cc_mode(mode_report(3)))
        self.assertIsNone(chutes.chutes_gpu_cc_mode(mode_report(1, version=0)))
        no_flag = {"evidence": spdm_report({34: (1).to_bytes(4, "little")})}
        self.assertIsNone(chutes.chutes_gpu_cc_mode(no_flag))

    def test_truncated_reports_are_rejected(self):
        report = base64.b64decode(mode_report(1)["evidence"])
        for cut in (10, 50, len(report) - 100):
            with self.subTest(cut=cut):
                truncated = {"evidence": base64.b64encode(report[:cut]).decode()}
                with self.assertRaises(ValueError):
                    chutes.chutes_gpu_cc_mode(truncated)

    def test_fleet_mode_needs_every_gpu(self):
        self.assertEqual(chutes.chutes_gpu_fleet_mode([mode_report(1)] * 8), "mpt")
        self.assertEqual(chutes.chutes_gpu_fleet_mode([mode_report(1), mode_report(2)]), "mixed")
        self.assertIsNone(chutes.chutes_gpu_fleet_mode([mode_report(1), mode_report(1, version=0)]))
        self.assertIsNone(chutes.chutes_gpu_fleet_mode([mode_report(1), {"evidence": "AAAA"}]))
        self.assertIsNone(chutes.chutes_gpu_fleet_mode([]))


class ProfileTests(unittest.TestCase):
    REPORT = {"report": {"TD10": {"mr_td": "aa", **{f"rt_mr{i}": f"b{i}" for i in range(4)}}}}

    def profile(self, **changes):
        base = {
            "name": "8xb300",
            "mrtd": "AA",
            "runtime_rtmrs": {f"RTMR{i}": f"B{i}" for i in range(4)},
            "gpu_count": 8,
            "expected_gpus": ["b300"],
        }
        return base | changes

    def test_matched_profile_keeps_gpu_count_and_class(self):
        match = chutes.chutes_measurement_profile(self.REPORT, [self.profile()])
        self.assertEqual(match, {"name": "8xb300", "gpu_count": 8, "expected_gpus": ["b300"]})
        other = self.profile(runtime_rtmrs={f"RTMR{i}": "ff" for i in range(4)})
        self.assertIsNone(chutes.chutes_measurement_profile(self.REPORT, [other]))

    def test_disagreeing_or_malformed_profiles_leave_gpu_facts_unknown(self):
        disagree = [self.profile(), self.profile(name="dup", gpu_count=7, expected_gpus=["h200"])]
        match = chutes.chutes_measurement_profile(self.REPORT, disagree)
        self.assertEqual(match["name"], "8xb300")
        self.assertIsNone(match["gpu_count"])
        self.assertIsNone(match["expected_gpus"])
        for count in (True, -1, "8", None):
            with self.subTest(count=count):
                match = chutes.chutes_measurement_profile(self.REPORT, [self.profile(gpu_count=count)])
                self.assertIsNone(match["gpu_count"])


NONCE = "aa" * 32


class NrasTests(unittest.TestCase):
    def setUp(self):
        self.key = ec.generate_private_key(ec.SECP384R1())
        jwk = jwt.algorithms.ECAlgorithm.to_jwk(self.key.public_key(), as_dict=True)
        jwk["kid"] = "nvidia-key"
        self.signing_keys = {"nvidia-key": jwt.PyJWK.from_dict(jwk)}

    def token(self, claims, key=None):
        claims = {"iss": chutes.NRAS_ORIGIN, "exp": int(time.time()) + 600} | claims
        return jwt.encode(claims, key or self.key, algorithm="ES384", headers={"kid": "nvidia-key"})

    def gpu_token(self, index, **overrides):
        return self.token({
            "eat_nonce": NONCE,
            "measres": "success",
            "x-nvidia-gpu-attestation-report-signature-verified": True,
            "x-nvidia-gpu-attestation-report-nonce-match": True,
            "x-nvidia-gpu-arch-check": True,
            "secboot": True,
            "dbgstat": "disabled",
            "ueid": f"device-{index}",
        } | overrides)

    def response(self, gpus, *, digests=None, **platform):
        submods = {
            name: ["DIGEST", ["SHA-256", hashlib.sha256(token.encode()).hexdigest()]]
            for name, token in gpus.items()
        }
        submods.update(digests or {})
        platform_token = self.token({
            "sub": "NVIDIA-PLATFORM-ATTESTATION",
            "eat_nonce": NONCE,
            "x-nvidia-overall-att-result": True,
            "submods": submods,
        } | platform)
        return [["JWT", platform_token], gpus]

    def verdict(self, tokens, count=2):
        return chutes.chutes_nras_gpu_verdict(tokens, count, NONCE, self.signing_keys)

    def test_every_gpu_must_pass_on_its_own(self):
        good = {"GPU-0": self.gpu_token(0), "GPU-1": self.gpu_token(1)}
        self.assertEqual(self.verdict(self.response(good)), (True, True))
        failures = {
            "measurement mismatch": {"measres": "fail"},
            "report signature": {"x-nvidia-gpu-attestation-report-signature-verified": False},
            "report nonce": {"x-nvidia-gpu-attestation-report-nonce-match": False},
            "arch": {"x-nvidia-gpu-arch-check": False},
            "secure boot off": {"secboot": False},
            "debug on": {"dbgstat": "enabled"},
            "token nonce": {"eat_nonce": "bb" * 32},
            "no device id": {"ueid": None},
        }
        for case, overrides in failures.items():
            with self.subTest(case=case):
                gpus = {"GPU-0": self.gpu_token(0), "GPU-1": self.gpu_token(1, **overrides)}
                self.assertEqual(self.verdict(self.response(gpus)), (True, False))

    def test_gpu_set_must_match_the_submitted_evidence(self):
        same_device = {"GPU-0": self.gpu_token(0), "GPU-1": self.gpu_token(0)}
        self.assertEqual(self.verdict(self.response(same_device)), (True, False))
        one = {"GPU-0": self.gpu_token(0)}
        self.assertEqual(self.verdict(self.response(one)), (True, False))
        good = {"GPU-0": self.gpu_token(0), "GPU-1": self.gpu_token(1)}
        wrong_digest = {"GPU-1": ["DIGEST", ["SHA-256", "00" * 32]]}
        self.assertEqual(self.verdict(self.response(good, digests=wrong_digest)), (True, False))
        extra_submod = {"GPU-2": ["DIGEST", ["SHA-256", "00" * 32]]}
        self.assertEqual(self.verdict(self.response(good, digests=extra_submod)), (True, False))

    def test_platform_verdict_and_signatures_are_required(self):
        good = {"GPU-0": self.gpu_token(0), "GPU-1": self.gpu_token(1)}
        overall_false = self.response(good, **{"x-nvidia-overall-att-result": False})
        self.assertEqual(self.verdict(overall_false), (True, False))
        self.assertEqual(self.verdict(self.response(good, eat_nonce="bb" * 32)), (False, False))
        forged = {"GPU-0": self.gpu_token(0), "GPU-1": self.token(
            jwt.decode(self.gpu_token(1), options={"verify_signature": False}),
            key=ec.generate_private_key(ec.SECP384R1()),
        )}
        with self.assertRaises(jwt.InvalidSignatureError):
            self.verdict(self.response(forged))
        for malformed in ([["JWT", "x"]], {"not": "a list"}, [["JWS", "x"], {}]):
            with self.subTest(malformed=malformed), self.assertRaises(ValueError):
                self.verdict(malformed)

    def test_platform_token_must_be_signed_fresh_and_from_nras(self):
        gpus = [dict(mode_report(1), arch="BLACKWELL") for _ in range(2)]
        metadata = chutes.chutes_gpu_metadata(None, gpus, {"gpu_count": 2, "expected_gpus": ["b300"]})
        good = {"GPU-0": self.gpu_token(0), "GPU-1": self.gpu_token(1)}
        platform = jwt.decode(self.response(good)[0][1], options={"verify_signature": False})
        cases = {
            "unsigned": jwt.encode(platform, None, algorithm="none", headers={"kid": "nvidia-key"}),
            "unknown key": jwt.encode(platform, self.key, algorithm="ES384", headers={"kid": "other"}),
            "wrong issuer": self.token(platform | {"iss": "https://other.example"}),
            "wrong subject": self.token(platform | {"sub": "GPU"}),
            "expired": self.token(platform | {"exp": 0}),
        }
        for case, platform_token in cases.items():
            with self.subTest(case=case):
                tokens = [["JWT", platform_token], good]
                response = SimpleNamespace(status_code=200, json=lambda tokens=tokens: tokens)
                with patch("requests.post", return_value=response):
                    result = chutes.chutes_verify_gpu(gpus, NONCE, self.signing_keys, metadata)
                self.assertFalse(result["gpu_verified"])
                self.assertIsNone(result["gpu_evidence_nonce_matched"])
                self.assertIsNone(result["gpu_multi_gpu_mode"])

    def test_mode_is_read_only_after_nras_passes(self):
        gpus = [dict(mode_report(1), arch="BLACKWELL") for _ in range(2)]
        metadata = chutes.chutes_gpu_metadata(None, gpus, {"gpu_count": 2, "expected_gpus": ["b300"]})
        passing = self.response({"GPU-0": self.gpu_token(0), "GPU-1": self.gpu_token(1)})
        failing = self.response({"GPU-0": self.gpu_token(0), "GPU-1": self.gpu_token(1, measres="fail")})
        for tokens, verified, mode in ((passing, True, "mpt"), (failing, False, None)):
            with self.subTest(verified=verified):
                response = SimpleNamespace(status_code=200, json=lambda tokens=tokens: tokens)
                with patch("requests.post", return_value=response) as post:
                    result = chutes.chutes_verify_gpu(gpus, NONCE, self.signing_keys, metadata)
                self.assertEqual(post.call_args.kwargs["json"]["evidence_list"], gpus)
                self.assertIs(result["gpu_verified"], verified)
                # A passing NRAS check does not show which machine's GPUs these are.
                self.assertIs(result["gpu_evidence_machine_bound"], False)
                self.assertTrue(result["gpu_evidence_nonce_matched"])
                self.assertEqual(result["gpu_multi_gpu_mode"], mode)
                self.assertEqual(result["gpu_evidence_count"], 2)
                self.assertEqual(result["profile_gpu_count"], 2)
        with patch("requests.post", return_value=SimpleNamespace(status_code=503)):
            result = chutes.chutes_verify_gpu(gpus, NONCE, self.signing_keys, metadata)
        self.assertEqual(result, metadata)

    def test_unsigned_evidence_is_recorded_but_never_checked(self):
        profile = {"gpu_count": 8, "expected_gpus": ["h200"]}
        metadata = chutes.chutes_gpu_metadata([{"arch": "HOPPER"}], None, profile)
        self.assertTrue(metadata["gpu_evidence_present"])
        self.assertFalse(metadata["gpu_evidence_signed"])
        self.assertIsNone(metadata["gpu_evidence_count"])
        self.assertIsNone(metadata["gpu_arch"])
        self.assertFalse(metadata["gpu_verified"])
        self.assertIs(metadata["gpu_evidence_machine_bound"], False)
        self.assertEqual(metadata["profile_gpu_count"], 8)


if __name__ == "__main__":
    unittest.main()
