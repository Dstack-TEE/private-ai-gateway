import asyncio
import base64
import contextlib
import datetime
import hashlib
import io
import json
import time
import unittest
from contextlib import redirect_stdout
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


def signed_instance(*, quote_key="quote", gpu_key="nvtrust_evidence", body_quote=None, nonce=NONCE):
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
        "evidence": {quote_key: body_quote or quote_b64, gpu_key: json.dumps(gpus)},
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
        # Every sek8s spelling is live: before 1.5.0, 1.5.0, and from 1.6.0.
        for quote_key, gpu_key in (
            ("tdx_quote", "nvtrust_evidence"), ("quote", "nvtrust_evidence"), ("quote", "gpu_evidence"),
        ):
            with self.subTest(quote_key=quote_key, gpu_key=gpu_key):
                evidence, quote, gpus = signed_instance(quote_key=quote_key, gpu_key=gpu_key)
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


CHUTE_ID = "11111111-2222-4333-8444-555555555555"
KEY = base64.b64encode(b"key").decode()
# One published measurement per VM image version, told apart by MRTD.
VERSIONS = {"1.5.0": b"\x15" * 48, "1.6.0": b"\x16" * 48, "1.10.0-rc1": b"\x1a" * 48}


def sha256(value):
    return hashlib.sha256(value.encode()).digest()


def workload_evidence(instance_id, nonce, version, *, bind_workload):
    """Instance evidence whose quote binds what a VM of that layout binds."""
    entry = {"instance_id": instance_id, "tee_type": "tdx", "workload": None}
    bound = sha256(nonce + KEY)
    if bind_workload:
        entry |= {
            "workload": {
                "image_digest": "sha256:" + "ab" * 32,
                "chute_id": CHUTE_ID,
                "config_id": f"config-{instance_id}",
            },
            "gpu_evidence_raw": '[{"arch": "HOPPER"}]',
            "nvswitch_evidence_raw": "[]",
        }
        bound = hashlib.sha256(
            bound + bytes.fromhex("ab" * 32) + sha256(CHUTE_ID) + sha256(f"config-{instance_id}")
            + sha256(entry["gpu_evidence_raw"]) + sha256(entry["nvswitch_evidence_raw"])
        ).digest()
    quote = bytearray(48 + 584)
    quote[48 + 136 : 48 + 184] = VERSIONS[version]
    quote[568:600] = bound
    return entry | {"quote": base64.b64encode(quote).decode()}


def verify(instances, *, listed=None, profiles=None):
    """Run the verifier over (version, bind_workload, tamper) instances named i0, i1, ..."""
    zero = "00" * 48
    rtmrs = {f"rtmr{i}": zero for i in range(4)}
    if profiles is None:
        profiles = [
            {"name": version, "version": version, "mrtd": mrtd.hex()} | rtmrs
            for version, mrtd in VERSIONS.items()
        ]

    def fetch(url, params=None, **_kwargs):
        if url.endswith("/measurements"):
            data = profiles
        elif url.endswith("/evidence"):
            data = {"evidence": []}
            for index, (version, bind_workload, tamper) in enumerate(instances):
                entry = workload_evidence(
                    f"i{index}", params["nonce"], version, bind_workload=bind_workload
                )
                tamper(entry)
                data["evidence"].append(entry)
        else:
            data = {"instances": [
                {"instance_id": f"i{index}", "e2e_pubkey": KEY, "config_id": f"config-i{index}"}
                | (listed or {})
                for index in range(len(instances))
            ]}
        response = requests.Response()
        response.status_code = 200
        response.raw = io.BytesIO(json.dumps(data).encode())
        return response

    async def verified_quote(quote):
        td10 = {"mr_td": quote[48 + 136 : 48 + 184].hex()} | {f"rt_mr{i}": zero for i in range(4)}
        report = {"status": "UpToDate", "report": {"TD10": td10}}
        return SimpleNamespace(advisory_ids=[], to_json=lambda: json.dumps(report))

    output = io.StringIO()
    with (
        patch("requests.get", side_effect=fetch),
        patch.object(chutes, "verify_tdx_quote", verified_quote),
        redirect_stdout(output),
    ):
        asyncio.run(chutes.verify_chutes({
            "model_id": CHUTE_ID,
            "provider_options": {"chutes_api_key": "fixture", "chutes_e2ee_discovery_rounds": "1"},
        }))
    result = json.loads(output.getvalue())
    return [binding["key_id"] for binding in result.get("channel_bindings") or []], result


def untampered(_entry):
    pass


def set_workload(**fields):
    return lambda entry: entry["workload"].update(fields)


class ReportDataLayoutTests(unittest.TestCase):
    def assert_rejected(self, version, bind_workload, tamper, message, **kwargs):
        accepted, result = verify([(version, bind_workload, tamper)], **kwargs)
        self.assertEqual(accepted, [])
        self.assertEqual(result["failure"], "no_channel_binding")
        self.assertIn(message, result["reason"])

    def test_each_vm_version_accepts_only_its_own_layout(self):
        for version, bind_workload in (("1.5.0", False), ("1.6.0", True), ("1.10.0-rc1", True)):
            with self.subTest(version=version):
                accepted, _ = verify([(version, bind_workload, untampered)])
                self.assertEqual(accepted, ["i0"])
        self.assert_rejected("1.6.0", False, untampered, "has no workload")
        self.assert_rejected("1.5.0", True, untampered, "does not bind")
        # Dropping the unsigned field does not select the other layout.
        self.assert_rejected(
            "1.5.0", True, lambda entry: entry.pop("workload"), "does not match report_data"
        )

    def test_tampered_workload_is_rejected(self):
        cases = [
            ("digest", set_workload(image_digest="sha256:" + "cd" * 32), "does not match report_data"),
            ("other chute", set_workload(chute_id="other"), "another chute"),
            ("other config", set_workload(config_id="other"), "config_id"),
            ("GPU evidence", lambda e: e.update(gpu_evidence_raw="[]"), "does not match report_data"),
            ("NVSwitch evidence", lambda e: e.update(nvswitch_evidence_raw="[{}]"), "does not match report_data"),
            ("missing raw evidence", lambda e: e.update(nvswitch_evidence_raw=None), "malformed"),
            ("workload type", lambda e: e.update(workload=["x"]), "has no workload"),
            ("digest type", set_workload(image_digest=7), "malformed"),
            ("digest hex", set_workload(image_digest="sha256:zz"), "malformed"),
            ("config type", set_workload(config_id={}), "malformed"),
        ]
        for case, tamper, message in cases:
            with self.subTest(case=case):
                self.assert_rejected("1.6.0", True, tamper, message)

    def test_quote_bound_ids_must_match_the_request_and_the_instance_list(self):
        # Quote and evidence agree here; only the expected values differ.
        for config_id in ("config-other", None):
            with self.subTest(config_id=config_id):
                self.assert_rejected(
                    "1.6.0", True, untampered, "config_id", listed={"config_id": config_id}
                )
        with patch.object(chutes, "chutes_resolve_id", return_value=CHUTE_ID.replace("1", "2")):
            self.assert_rejected("1.6.0", True, untampered, "another chute")

    def test_measurement_without_a_valid_version_is_rejected(self):
        for version in (None, "1.6", "latest"):
            profile = {"name": "p", "version": version, "mrtd": VERSIONS["1.6.0"].hex()}
            profile |= {f"rtmr{i}": "00" * 48 for i in range(4)}
            with self.subTest(version=version):
                self.assert_rejected(
                    "1.6.0", True, untampered, "no valid VM image version", profiles=[profile]
                )

    def test_bad_instances_do_not_affect_good_ones(self):
        accepted, result = verify([
            ("1.5.0", False, untampered),
            ("1.6.0", True, lambda entry: entry.update(workload="x")),
            ("1.6.0", True, untampered),
            ("1.6.0", True, set_workload(chute_id="\ud800")),
        ])
        self.assertEqual(accepted, ["i0", "i2"])
        self.assertEqual(result["result"], "verified")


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
