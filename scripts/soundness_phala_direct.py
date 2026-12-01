#!/usr/bin/env python3
"""Hermetic soundness checks for the PhalaDirect provider verifier bridge.

Exercises verify_phala_direct end-to-end with the HTTP fetch, the dstack
verifier, and the NVIDIA GPU verifier stubbed, but with the REAL report_data
binding logic (verify_report_data + _tdx_report_data_hex). The stub HTTP server
reads the fresh nonce the bridge generates from the request URL and binds it into
a synthetic version-2 report, so the genuine path actually round-trips the
nonce + signing-address + TLS-SPKI binding.

Pins:
  - a genuine version-2 report verifies and emits a tls_spki_sha256 channel
    binding (origin = url_origin, spki = tls_cert_fingerprint) plus the granular
    tcb_status claim;
  - a missing tls_cert_fingerprint, a broken report_data binding (swapped
    fingerprint), an app_compose that is not the RTMR3-measured compose (even with
    a self-consistent info.compose_hash), a missing measured compose hash, and a
    dstack failure are each rejected;
  - the platform must run a production dstack OS image with an UpToDate TCB: a
    dev or unresolvable image, a missing TCB status, and a Revoked TCB are always
    rejected; an OutOfDate TCB passes only with the gateway's allow_stale_tcb;
  - the CVM must boot its keys from a KMS whose root CA public key is in the
    gateway's static allowlist: an unlisted key, a non-KMS key provider, a
    missing or malformed key provider, and an empty allowlist are rejected;
  - when the gateway config sets accepted_dstack_app_ids, the measured app ID
    must be listed for the attested KMS: an unlisted app ID, an app ID listed
    only under another KMS, and an empty allowlist are rejected; a missing app
    ID is always rejected;
  - GPUs follow the attested num_gpus: a CVM with GPUs needs the measured
    boot-time GPU attestation in CC or Protected PCIe mode (a missing event,
    a bad outcome, a device count other than num_gpus, or an event emitted
    after system-ready is rejected); a CPU-only CVM is verified without it but
    rejected if it carries an nvidia_payload; runtime GPU failures are
    recorded, not rejected.

No network, no localhost:8080, no NRAS. Run: uv run python scripts/soundness_phala_direct.py
"""

from __future__ import annotations

import asyncio
import hashlib
import io
import json
import os
import sys
import tarfile
import tempfile
import types
from contextlib import redirect_stdout
from unittest.mock import patch

sys.path.append(os.path.dirname(os.path.abspath(__file__)))

import requests as requests_mod  # noqa: E402
import dstack_os_image as osimg_mod  # noqa: E402
import private_ai_provider_verifier as bridge  # noqa: E402
from confidential_verifier.verifiers import dstack as dstack_mod  # noqa: E402
from confidential_verifier.verifiers import nvidia as nvidia_mod  # noqa: E402

ADDR = "11" * 20  # 20-byte ECDSA signing address (no 0x)
FP = "ab" * 32  # genuine custom-domain SPKI fingerprint
URL_ORIGIN = "https://model-a.phala.example"
# Real seeded dstack OS image hashes, so OS resolution stays offline via
# dstack_os_image.KNOWN_OS_IMAGES: production 0.6.5 and dev 0.5.9.
SEED_PROD_HASH = "4771a29e03e93f0e2d5e37174cd8bb1112942c9689deb36b16c5df9e183d8623"
SEED_DEV_HASH = "0e09f2bcb510c682b461d16b97192c710886db582852991e05146291063f890b"
APP_COMPOSE = "services: []"
# The compose-hash event the stub dstack verifier reports as replayed into RTMR3.
MEASURED_COMPOSE_HASH = hashlib.sha256(APP_COMPOSE.encode()).hexdigest()
# Published dstack KMS root CA public keys (DER SPKI hex).
PHALA_KMS_CA = "3059301306072a8648ce3d020106082a8648ce3d03010703420004e8e325a477b0bf22800dc927a46c68638938d283fe73d1f9028eeac7028193f3470122193875f598b7addc503e534712ab437b4120776bbac32ddf8897f844ee"
BASE_KMS_CA = "3059301306072a8648ce3d020106082a8648ce3d030107034200048bf84f52911056474c207cb50b4e8010d984f8975ea57b8f0c8b17502181c283e93a68a9864ad19f629508cc699f125be3871ec2e26ab0597e5bca4e29b7425f"
ETHEREUM_KMS_CA = "3059301306072a8648ce3d020106082a8648ce3d03010703420004daad2c8833eae6d5912fdc9b1d088caa771120fab387a019acced35f40951561a97621078a66008aaa15c51420086960be14b24dc326b5c012038fdd68812710"
PUBLISHED_KMS_CAS = (PHALA_KMS_CA, BASE_KMS_CA, ETHEREUM_KMS_CA)
# app_info.key_provider_info as dstack-verifier 0.6.3 returned it for a live
# Phala model CVM: hex of the measured key-provider event payload.
PHALA_KEY_PROVIDER_INFO = "7b226e616d65223a226b6d73222c226964223a223330353933303133303630373261383634386365336430323031303630383261383634386365336430333031303730333432303030346538653332356134373762306266323238303064633932376134366336383633383933386432383366653733643166393032386565616337303238313933663334373031323231393338373566353938623761646463353033653533343731326162343337623431323037373662626163333264646638383937663834346565227d"
# The measured app-id event the stub dstack verifier reports (hex, no 0x).
APP_ID = "7d9b2e9c0f8a4e5d6c3b2a1908f7e6d5c4b3a291"


def _key_provider_info(name: str, provider_id: str) -> str:
    return json.dumps({"name": name, "id": provider_id}, separators=(",", ":")).encode().hex()


RUNTIME_EVENT = 0x08000001
GOOD_GPU = {
    "version": 3, "provider": "nvidia", "devices": 2, "cc_mode": "on", "devtools": False,
    "dbgstat": "disabled", "secboot": True, "evidence_sha256": "cd" * 32,
}


def _event(name: str, payload: bytes) -> dict:
    """A dstack RTMR3 runtime event, as the dstack verifier has replayed it."""
    return {"imr": 3, "event_type": RUNTIME_EVENT, "event": name, "event_payload": payload.hex()}


def _event_log(gpu: dict | None = GOOD_GPU, *, after_ready: bool = False) -> str:
    gpu_events = [] if gpu is None else [_event("gpu-attestation", json.dumps(gpu).encode())]
    events = [_event("compose-hash", bytes.fromhex(MEASURED_COMPOSE_HASH))]
    ready = [_event("system-ready", b"")]
    events += ready + gpu_events if after_ready else gpu_events + ready
    return json.dumps(events)


def _synthetic_quote(report_data_hex: str, debug: bool = False) -> str:
    """A synthetic TDX v4 quote with report_data at the canonical offset, so the
    real _tdx_report_data_hex extracts it (matches scripts/soundness_report_data.py)."""
    rd = bytes.fromhex(report_data_hex)
    body = bytearray(b"\x11" * 520)
    body[120] = 0x01 if debug else 0x00  # TD_ATTRIBUTES TUD byte (bit0 = DEBUG)
    return (b"\x00" * 48 + bytes(body) + rd + b"\x99" * 16).hex()


def _report(nonce_hex: str, *, bind_fp: str = FP, report_fp: str | None = FP, gpu_nonce: str | None = None, debug: bool = False, app_compose: str = APP_COMPOSE, event_log: str | None = None, num_gpus: int = 2) -> dict:
    """Build a version-2 report for a given nonce.

    bind_fp    : fingerprint mixed into report_data[0:32] (genuine = FP).
    report_fp  : fingerprint advertised in the report body (None ⇒ omit the field).
    debug      : set the TD_ATTRIBUTES TUD byte so the quote reads as debug mode.
    app_compose: compose served in tcb_info; info.compose_hash always matches it.
    """
    first = hashlib.sha256(bytes.fromhex(ADDR) + bytes.fromhex(bind_fp)).digest()
    report_data_hex = (first + bytes.fromhex(nonce_hex)).hex()
    attestation = {
        "signing_address": "0x" + ADDR,
        "signing_algo": "ecdsa",
        "request_nonce": nonce_hex,
        "intel_quote": _synthetic_quote(report_data_hex, debug=debug),
        "nvidia_payload": json.dumps(
            {"nonce": gpu_nonce or nonce_hex, "evidence_list": [{"arch": "HOPPER"}], "arch": "HOPPER"}
        ),
        "info": {
            "compose_hash": hashlib.sha256(app_compose.encode()).hexdigest(),
            "tcb_info": {"app_compose": app_compose},
        },
        "event_log": _event_log() if event_log is None else event_log,
        "vm_config": json.dumps({"num_gpus": num_gpus}),
        "version": 2,
    }
    if report_fp is not None:
        attestation["tls_cert_fingerprint"] = report_fp
    attestation["all_attestations"] = [dict(attestation)]
    return attestation


class _Resp:
    """Minimal stand-in for a requests.Response (the bridge calls .raise_for_status / .json)."""

    def __init__(self, payload: dict):
        self._payload = payload

    def raise_for_status(self) -> None:
        return None

    def json(self) -> dict:
        return self._payload


def _make_requests_get(report_builder):
    def _get(url, params=None, headers=None, timeout=None):
        nonce = (params or {}).get("nonce")
        return _Resp(report_builder(nonce))

    return _get


class _StubDstack:
    def __init__(
        self,
        url=None,
        *,
        is_valid=True,
        os_image_hash=SEED_PROD_HASH,
        compose_hash=MEASURED_COMPOSE_HASH,
        tcb_status="UpToDate",
        key_provider_info=PHALA_KEY_PROVIDER_INFO,
        app_id=APP_ID,
    ):
        self._is_valid = is_valid
        self._app_id = app_id
        self._os_image_hash = os_image_hash
        self._compose_hash = compose_hash
        self._tcb_status = tcb_status
        self._key_provider_info = key_provider_info

    def verify(self, quote, event_log, vm_config):
        if not self._is_valid:
            return {"is_valid": False, "reason": "stub dstack failure"}
        # Intentionally omit report_data so the bridge falls back to parsing it
        # from the quote via the real _tdx_report_data_hex. Surface os_image_hash
        # and the event-log compose_hash under app_info, matching the live
        # dstack-verifier >= 0.5.6 response shape.
        app_info = {}
        if self._os_image_hash is not None:
            app_info["os_image_hash"] = self._os_image_hash
        if self._compose_hash is not None:
            app_info["compose_hash"] = self._compose_hash
        if self._key_provider_info is not None:
            app_info["key_provider_info"] = self._key_provider_info
        if self._app_id is not None:
            app_info["app_id"] = self._app_id
        details = {"app_info": app_info}
        if self._tcb_status is not None:
            details["tcb_status"] = self._tcb_status
        return {"is_valid": True, "details": details}


def _stub_gpu(ok=True):
    class _G:
        async def verify(self, payload):
            return types.SimpleNamespace(
                model_verified=ok, error=None if ok else "stub gpu failure"
            )

    return lambda: _G()


def _run(
    *,
    report_builder,
    dstack_valid=True,
    gpu_ok=True,
    os_image_hash=SEED_PROD_HASH,
    compose_hash=MEASURED_COMPOSE_HASH,
    accepted_subjects=(),
    tcb_status="UpToDate",
    allow_stale_tcb=False,
    key_provider_info=PHALA_KEY_PROVIDER_INFO,
    accepted_kms_cas=PUBLISHED_KMS_CAS,
    app_id=APP_ID,
    accepted_app_ids=None,
) -> dict:
    """Run verify_phala_direct with stubs and return the emitted JSON result.

    OS-image resolution stays offline: seeded hashes resolve from
    KNOWN_OS_IMAGES, and DSTACK_OS_IMAGE_OFFLINE blocks any network for unseeded
    ones (so an unknown hash cannot resolve).
    """
    orig_get = requests_mod.get
    orig_dstack = dstack_mod.DstackVerifier
    orig_gpu = nvidia_mod.NvidiaGpuVerifier
    orig_offline = os.environ.get("DSTACK_OS_IMAGE_OFFLINE")
    requests_mod.get = _make_requests_get(report_builder)
    dstack_mod.DstackVerifier = lambda url=None: _StubDstack(
        url,
        is_valid=dstack_valid,
        os_image_hash=os_image_hash,
        compose_hash=compose_hash,
        tcb_status=tcb_status,
        key_provider_info=key_provider_info,
        app_id=app_id,
    )
    nvidia_mod.NvidiaGpuVerifier = _stub_gpu(gpu_ok)
    os.environ["DSTACK_OS_IMAGE_OFFLINE"] = "1"
    request = {
        "provider": "phala-direct",
        "upstream_name": "phala-a",
        "url_origin": URL_ORIGIN,
        "model_id": "test-model",
        "provider_options": {
            "phala_direct_bearer_token": "tok",
            **{f"phala_direct_accepted_subject:{subject}": "true" for subject in accepted_subjects},
            **({"allow_stale_tcb": "true"} if allow_stale_tcb else {}),
            **{f"accepted_dstack_kms_root_ca_public_key:{key}": "true" for key in accepted_kms_cas},
            **({"accepted_dstack_app_ids_enforced": "true"} if accepted_app_ids is not None else {}),
            **{
                f"accepted_dstack_app_id:{kms}:{listed}": "true"
                for kms, listed in (accepted_app_ids or ())
            },
        },
        "timeout_seconds": 5,
    }
    buf = io.StringIO()
    try:
        with redirect_stdout(buf):
            asyncio.run(bridge.verify_phala_direct(request))
    finally:
        requests_mod.get = orig_get
        dstack_mod.DstackVerifier = orig_dstack
        nvidia_mod.NvidiaGpuVerifier = orig_gpu
        if orig_offline is None:
            os.environ.pop("DSTACK_OS_IMAGE_OFFLINE", None)
        else:
            os.environ["DSTACK_OS_IMAGE_OFFLINE"] = orig_offline
    return json.loads(buf.getvalue())


def check() -> list[str]:
    f: list[str] = []

    # --- genuine version-2 report ---
    out = _run(report_builder=lambda n: _report(n))
    if out.get("result") != "verified":
        f.append(f"genuine: expected verified, got {out!r}")
    else:
        bindings = out.get("channel_bindings") or []
        if bindings != [
            {"type": "tls_spki_sha256", "origin": URL_ORIGIN, "spki_sha256": FP}
        ]:
            f.append(f"genuine: unexpected channel binding {bindings!r}")
        claims = out.get("provider_claims") or {}
        if claims.get("tcb_status") != "UpToDate":
            f.append("genuine: tcb_status claim not surfaced from dstack details")
        if claims.get("signing_address") != "0x" + ADDR:
            f.append("genuine: signing_address claim missing")
        if claims.get("gpu_verified") is not True:
            f.append("genuine: expected gpu_verified true for a fresh GPU pass")
        # OS-image provenance: the attested os_image_hash resolves (offline, from the
        # seed map) to a production image.
        if claims.get("os_image_hash") != SEED_PROD_HASH:
            f.append(f"genuine: os_image_hash not surfaced ({claims.get('os_image_hash')!r})")
        if claims.get("os_image_is_dev") is not False:
            f.append("genuine: production image must surface os_image_is_dev=false")
        if claims.get("production_os_image") is not True:
            f.append("genuine: production image must yield production_os_image=true")
        if claims.get("os_image_version") != "0.6.5":
            f.append("genuine: os_image_version not surfaced from resolved metadata")
        if claims.get("kms_root_ca_public_key") != PHALA_KMS_CA:
            f.append(f"genuine: kms_root_ca_public_key not surfaced ({claims.get('kms_root_ca_public_key')!r})")
        if claims.get("app_id") != APP_ID:
            f.append(f"genuine: app_id not surfaced ({claims.get('app_id')!r})")
        if out.get("verifier_id") != "private-ai-verifier/phala-direct/v1":
            f.append(f"genuine: unexpected verifier_id {out.get('verifier_id')!r}")
        if claims.get("compose_hash_verified") is not True:
            f.append("genuine: expected compose_hash_verified true")
        boot = claims.get("gpu_boot_attestation") or {}
        if boot.get("devices") != 2 or boot.get("cc_mode") != "on":
            f.append(f"genuine: gpu_boot_attestation not surfaced ({boot!r})")

    # --- the measured boot-time GPU attestation is required ---
    gpu_cases = {
        "gpu-event-missing": (_event_log(None), "no dstack boot-time GPU attestation"),
        "gpu-cc-off": (_event_log({**GOOD_GPU, "cc_mode": "off"}), "neither confidential-computing nor Protected PCIe"),
        "gpu-devtools": (_event_log({**GOOD_GPU, "devtools": True}), "DevTools"),
        "gpu-debug": (_event_log({**GOOD_GPU, "dbgstat": "enabled"}), "debug"),
        "gpu-insecure-boot": (_event_log({**GOOD_GPU, "secboot": False}), "secure boot"),
        "gpu-partial": (_event_log({**GOOD_GPU, "devices": 1}), "covers 1 of 2 GPUs"),
        # An app could emit this name only after system-ready.
        "gpu-after-ready": (_event_log(after_ready=True), "no dstack boot-time GPU attestation"),
    }
    for label, (log, reason) in gpu_cases.items():
        out = _run(report_builder=lambda n, log=log: _report(n, event_log=log))
        if out.get("result") != "failed" or reason not in (out.get("reason") or ""):
            f.append(f"{label}: expected failure mentioning {reason!r}, got {out!r}")

    # --- Protected PCIe: dstack records cc_mode "ppcie" (event version 4) ---
    ppcie = _event_log({**GOOD_GPU, "version": 4, "cc_mode": "ppcie"})
    out = _run(report_builder=lambda n: _report(n, event_log=ppcie))
    if out.get("result") != "verified" or (out.get("provider_claims") or {}).get("gpu_boot_attestation", {}).get("cc_mode") != "ppcie":
        f.append(f"gpu-ppcie: expected verified with cc_mode ppcie, got {out!r}")

    # --- a CPU-only CVM: no GPU event needed, but no GPU evidence allowed ---
    def cpu_only(n):  # vllm-proxy CPU_ONLY omits nvidia_payload entirely
        report = _report(n, num_gpus=0, event_log=_event_log(None))
        for attestation in [report, *report["all_attestations"]]:
            attestation.pop("nvidia_payload")
        return report

    out = _run(report_builder=cpu_only)
    claims = out.get("provider_claims") or {}
    if out.get("result") != "verified" or claims.get("num_gpus") != 0 or claims.get("gpu_boot_attestation") is not None:
        f.append(f"cpu-only: expected verified with num_gpus 0, got {out!r}")
    out = _run(report_builder=lambda n: _report(n, num_gpus=0, event_log=_event_log(None)))
    if out.get("result") != "failed" or "presented GPU evidence" not in (out.get("reason") or ""):
        f.append(f"cpu-only-with-gpu-evidence: expected failure, got {out!r}")

    # --- swapped compose: info.compose_hash matches app_compose, but not the RTMR3 event ---
    out = _run(report_builder=lambda n: _report(n, app_compose="services: [evil]"))
    if out.get("result") != "failed" or "RTMR3 compose hash" not in (out.get("reason") or ""):
        f.append(f"swapped-compose: expected RTMR3 compose mismatch, got {out!r}")

    # --- no measured compose hash from the dstack verifier → fail closed ---
    out = _run(report_builder=lambda n: _report(n), compose_hash=None)
    if out.get("result") != "failed" or "compose hash" not in (out.get("reason") or ""):
        f.append(f"no-measured-compose: expected failure, got {out!r}")

    foreign_subject = "app-id:0x" + "ab" * 20
    out = _run(report_builder=lambda n: _report(n), accepted_subjects=(foreign_subject,))
    if out.get("result") != "verified":
        f.append(f"foreign-subject: expected verification without a compose pin, got {out!r}")

    # --- a matching measured compose pin permits verification in a mixed list ---
    out = _run(
        report_builder=lambda n: _report(n),
        accepted_subjects=(foreign_subject, f"dstack-compose:sha256:{MEASURED_COMPOSE_HASH}"),
    )
    if out.get("result") != "verified":
        f.append(f"compose-pin-match: expected verified, got {out!r}")

    # --- a foreign subject cannot satisfy a mismatching compose pin ---
    out = _run(
        report_builder=lambda n: _report(n),
        accepted_subjects=(foreign_subject, "dstack-compose:sha256:" + "ab" * 32),
    )
    if out.get("result") != "failed" or out.get("failure") != "provenance_not_accepted":
        f.append(f"compose-pin-mismatch: expected provenance rejection, got {out!r}")

    # --- the added production releases resolve from their measured hashes offline ---
    production_images = {
        "0.6.6": "5aa762ee7cddc62174c13e1081d56f7ab2a9aebc513973a1d63b3775fda250ec",
        "0.6.5": "4771a29e03e93f0e2d5e37174cd8bb1112942c9689deb36b16c5df9e183d8623",
        "0.6.3": "38a6f97b60e47eb9d68c13246bbd872e83fb9b39d178b4e0d3091285cd07b572",
        "0.5.15": "4597735f1a38ad8ec9f781356b88737fc052062deb7c9aaa4be89bf1b35643ca",
    }
    for version, image_hash in production_images.items():
        out = _run(report_builder=lambda n: _report(n), os_image_hash=image_hash)
        claims = out.get("provider_claims") or {}
        if out.get("result") != "verified" or (
            claims.get("production_os_image") is not True
            or claims.get("os_image_is_dev") is not False
            or claims.get("os_image_version") != version
        ):
            f.append(f"prod-image-{version}: expected verified with production OS, got {out!r}")

    # --- a dev OS image, an unresolvable one (unknown + offline), and none are rejected ---
    for label, image_hash, reason in [
        ("dev-image", SEED_DEV_HASH, "dev build"),
        ("unknown-image", "ff" * 32, "does not resolve"),
        ("no-image", None, "does not resolve"),
    ]:
        out = _run(report_builder=lambda n: _report(n), os_image_hash=image_hash)
        if (
            out.get("result") != "failed"
            or out.get("failure") != "policy_rejected"
            or reason not in (out.get("reason") or "")
        ):
            f.append(f"{label}: expected policy rejection citing {reason!r}, got {out!r}")

    # --- only UpToDate passes; allow_stale_tcb admits a stale TCB but never a
    # revoked or missing one ---
    tcb_cases = [
        ("tcb-out-of-date", "OutOfDate", False, None),
        ("tcb-revoked", "Revoked", False, None),
        ("tcb-missing", None, False, None),
        ("tcb-out-of-date-allowed", "OutOfDate", True, "OutOfDate"),
        ("tcb-revoked-allowed", "Revoked", True, None),
        ("tcb-missing-allowed", None, True, None),
    ]
    for label, status, allow, recorded in tcb_cases:
        out = _run(report_builder=lambda n: _report(n), tcb_status=status, allow_stale_tcb=allow)
        if recorded is None:
            if out.get("result") != "failed" or out.get("failure") != "policy_rejected":
                f.append(f"{label}: expected policy rejection, got {out!r}")
        elif (
            out.get("result") != "verified"
            or (out.get("provider_claims") or {}).get("tcb_status") != recorded
        ):
            f.append(f"{label}: expected verified with tcb_status {recorded!r}, got {out!r}")

    # --- each published KMS passes when listed; anything else is rejected ---
    for label, root_ca in [("kms-phala", PHALA_KMS_CA), ("kms-base", BASE_KMS_CA), ("kms-ethereum", ETHEREUM_KMS_CA)]:
        out = _run(report_builder=lambda n: _report(n), key_provider_info=_key_provider_info("kms", root_ca))
        if out.get("result") != "verified" or (out.get("provider_claims") or {}).get("kms_root_ca_public_key") != root_ca:
            f.append(f"{label}: expected verified with kms_root_ca_public_key {root_ca!r}, got {out!r}")
    kms_cases = [
        ("kms-unlisted", _key_provider_info("kms", "30" * 91), PUBLISHED_KMS_CAS, "is not accepted"),
        ("kms-listed-elsewhere", PHALA_KEY_PROVIDER_INFO, (BASE_KMS_CA, ETHEREUM_KMS_CA), "is not accepted"),
        ("kms-uppercase-id", _key_provider_info("kms", PHALA_KMS_CA.upper()), PUBLISHED_KMS_CAS, "is not accepted"),
        ("kms-local-provider", _key_provider_info("local", PHALA_KMS_CA), PUBLISHED_KMS_CAS, "not a KMS"),
        ("kms-missing", None, PUBLISHED_KMS_CAS, "no key provider"),
        ("kms-empty", "", PUBLISHED_KMS_CAS, "no key provider"),
        ("kms-not-hex", "zz", PUBLISHED_KMS_CAS, "not hex-encoded JSON"),
        ("kms-not-json", b"kms".hex(), PUBLISHED_KMS_CAS, "not hex-encoded JSON"),
        ("kms-empty-allowlist", PHALA_KEY_PROVIDER_INFO, (), "accepts no KMS root CA public keys"),
    ]
    for label, info, accepted, reason in kms_cases:
        out = _run(report_builder=lambda n: _report(n), key_provider_info=info, accepted_kms_cas=accepted)
        if (
            out.get("result") != "failed"
            or out.get("failure") != "policy_rejected"
            or reason not in (out.get("reason") or "")
        ):
            f.append(f"{label}: expected policy rejection citing {reason!r}, got {out!r}")

    # --- the app ID allowlist pins (KMS, app ID) pairs when configured ---
    other_app = "11" * 20
    out = _run(report_builder=lambda n: _report(n), accepted_app_ids=[(PHALA_KMS_CA, other_app), (PHALA_KMS_CA, APP_ID)])
    if out.get("result") != "verified" or (out.get("provider_claims") or {}).get("app_id") != APP_ID:
        f.append(f"app-id-listed: expected verified with app_id {APP_ID!r}, got {out!r}")
    app_cases = [
        ("app-id-unlisted", APP_ID, [(PHALA_KMS_CA, other_app)], "is not accepted"),
        ("app-id-other-kms", APP_ID, [(BASE_KMS_CA, APP_ID)], "is not accepted"),
        ("app-id-uppercase", APP_ID.upper(), [(PHALA_KMS_CA, APP_ID)], "is not accepted"),
        ("app-id-empty-allowlist", APP_ID, [], "accepts no dstack app IDs"),
        ("app-id-missing", None, [(PHALA_KMS_CA, APP_ID)], "no app ID"),
        ("app-id-missing-unpinned", None, None, "no app ID"),
        ("app-id-empty", "", None, "no app ID"),
    ]
    for label, measured, accepted, reason in app_cases:
        out = _run(report_builder=lambda n: _report(n), app_id=measured, accepted_app_ids=accepted)
        if (
            out.get("result") != "failed"
            or out.get("failure") != "policy_rejected"
            or reason not in (out.get("reason") or "")
        ):
            f.append(f"{label}: expected policy rejection citing {reason!r}, got {out!r}")

    # --- missing tls_cert_fingerprint (old proxy that ignored version=2) ---
    out = _run(report_builder=lambda n: _report(n, report_fp=None))
    if out.get("result") != "failed" or "tls_cert_fingerprint" not in (out.get("reason") or ""):
        f.append(f"missing-fp: expected failure citing tls_cert_fingerprint, got {out!r}")

    # --- swapped fingerprint: report advertises FP but report_data binds a different one ---
    out = _run(report_builder=lambda n: _report(n, bind_fp="cd" * 32, report_fp=FP))
    if out.get("result") != "failed" or "binding" not in (out.get("reason") or ""):
        f.append(f"swapped-fp: expected report_data binding failure, got {out!r}")

    # --- TD in debug mode (TD_ATTRIBUTES TUD byte set) → hard rejection ---
    out = _run(report_builder=lambda n: _report(n, debug=True))
    if out.get("result") != "failed" or "debug" not in (out.get("reason") or ""):
        f.append(f"debug-mode: expected debug-mode rejection, got {out!r}")

    # --- dstack verification fails (the CPU TEE gate) → hard rejection ---
    out = _run(report_builder=lambda n: _report(n), dstack_valid=False)
    if out.get("result") != "failed" or "dstack" not in (out.get("reason") or ""):
        f.append(f"dstack-fail: expected dstack failure, got {out!r}")

    # --- GPU is supplemental, never a gate ---
    # A GPU evidence nonce mismatch still VERIFIES; the outcome is recorded.
    out = _run(report_builder=lambda n: _report(n, gpu_nonce="99" * 32))
    if out.get("result") != "verified":
        f.append(f"gpu-nonce: GPU is supplemental, expected verified, got {out!r}")
    else:
        claims = out.get("provider_claims") or {}
        if claims.get("gpu_evidence_nonce_matched") is not False:
            f.append("gpu-nonce: expected gpu_evidence_nonce_matched=false")
        if claims.get("gpu_verified") is not False:
            f.append("gpu-nonce: stale GPU nonce must not count as gpu_verified")

    # A failed NRAS result still VERIFIES; gpu_verified is recorded false.
    out = _run(report_builder=lambda n: _report(n), gpu_ok=False)
    if out.get("result") != "verified":
        f.append(f"gpu-fail: GPU is supplemental, expected verified, got {out!r}")
    else:
        claims = out.get("provider_claims") or {}
        if claims.get("gpu_verified") is not False:
            f.append("gpu-fail: expected gpu_verified=false")
        if claims.get("gpu_evidence_present") is not True:
            f.append("gpu-fail: expected gpu_evidence_present=true")

    return f


def _build_image_archive(metadata: dict, *, pinned_metadata: dict | None = None) -> tuple[str, bytes]:
    """Build a synthetic dstack OS-image archive and return (os_image_hash, bytes).

    os_image_hash = SHA256(sha256sum.txt); sha256sum.txt pins SHA256(each file).
    If pinned_metadata is given, sha256sum.txt pins ITS digest while the archive
    ships `metadata` — i.e. a download server that swapped metadata.json after the
    manifest was fixed (the binding must reject this).
    """
    meta_bytes = json.dumps(metadata).encode("utf-8")
    manifest_meta = json.dumps(pinned_metadata).encode("utf-8") if pinned_metadata else meta_bytes
    files = {
        "ovmf.fd": b"firmware",
        "bzImage": b"kernel",
        "initramfs.cpio.gz": b"initrd",
        "metadata.json": meta_bytes,
    }
    digests = {name: hashlib.sha256(c).hexdigest() for name, c in files.items()}
    digests["metadata.json"] = hashlib.sha256(manifest_meta).hexdigest()
    sha_txt = ("".join(f"{digests[n]}  {n}\n" for n in files)).encode("utf-8")
    os_image_hash = hashlib.sha256(sha_txt).hexdigest()
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tf:
        for name, content in list(files.items()) + [("sha256sum.txt", sha_txt)]:
            info = tarfile.TarInfo(name)
            info.size = len(content)
            tf.addfile(info, io.BytesIO(content))
    return os_image_hash, buf.getvalue()


def check_os_image() -> list[str]:
    """Pin the os_image_hash -> is_dev binding the production_os_image claim rests on."""
    f: list[str] = []

    # Genuine archive: is_dev is bound to the hash and reads back.
    h, archive = _build_image_archive({"version": "9.9.9", "is_dev": True})
    try:
        meta = osimg_mod.verify_and_read_metadata(h, archive)
        if meta.get("is_dev") is not True:
            f.append("os-image: genuine archive did not read back is_dev=true")
    except ValueError as exc:
        f.append(f"os-image: genuine archive rejected: {exc}")

    # Tamper: ship is_dev=false but keep the manifest that pinned is_dev=true.
    # The os_image_hash still matches the manifest, but metadata.json no longer does.
    h2, archive2 = _build_image_archive(
        {"version": "9.9.9", "is_dev": False},
        pinned_metadata={"version": "9.9.9", "is_dev": True},
    )
    try:
        osimg_mod.verify_and_read_metadata(h2, archive2)
        f.append("os-image: a swapped metadata.json (flipped is_dev) was NOT rejected")
    except ValueError:
        pass

    # Tamper: a different os_image_hash than the archive hashes to.
    try:
        osimg_mod.verify_and_read_metadata("ab" * 32, archive)
        f.append("os-image: a wrong os_image_hash was NOT rejected")
    except ValueError:
        pass

    # End-to-end resolve over a file:// URL, with verification + on-disk cache.
    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, f"mr_{h}.tar.gz")
        with open(path, "wb") as fh:
            fh.write(archive)
        env_keys = ("DSTACK_OS_IMAGE_DOWNLOAD_URL", "DSTACK_OS_IMAGE_CACHE_DIR", "DSTACK_OS_IMAGE_OFFLINE")
        saved = {k: os.environ.get(k) for k in env_keys}
        try:
            os.environ["DSTACK_OS_IMAGE_DOWNLOAD_URL"] = "file://" + os.path.join(tmp, "mr_{}.tar.gz")
            os.environ["DSTACK_OS_IMAGE_CACHE_DIR"] = os.path.join(tmp, "cache")
            os.environ.pop("DSTACK_OS_IMAGE_OFFLINE", None)
            res = osimg_mod.resolve_os_image(h)
            if not res or res.get("is_dev") is not True or res.get("source") != "download":
                f.append(f"os-image: file:// resolve did not verify+return is_dev ({res!r})")
            # Offline now must still resolve from the on-disk cache written above.
            os.environ["DSTACK_OS_IMAGE_OFFLINE"] = "1"
            cached = osimg_mod.resolve_os_image(h)
            if not cached or cached.get("source") != "cache":
                f.append(f"os-image: resolved image was not cached for offline reuse ({cached!r})")
            # An unknown hash while offline is undecided, never fabricated.
            if osimg_mod.resolve_os_image("cc" * 32) is not None:
                f.append("os-image: an unknown hash offline must resolve to None")
        finally:
            for k, v in saved.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v

    return f


def main() -> int:
    with tempfile.TemporaryDirectory() as cache_dir, patch.dict(
        os.environ, {"DSTACK_OS_IMAGE_CACHE_DIR": cache_dir}
    ):
        failures = check() + check_os_image()
    if failures:
        print("PHALA-DIRECT BRIDGE SOUNDNESS FAILURES:")
        for item in failures:
            print(f"  - {item}")
        return 1
    print("phala-direct bridge soundness checks OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
