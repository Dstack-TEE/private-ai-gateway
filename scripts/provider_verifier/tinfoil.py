"""Tinfoil router verification with nonce-bound attestation documents."""

from __future__ import annotations

import asyncio
import base64
import contextlib
import hashlib
import json
import re
import sys
from typing import Any
from urllib.parse import urlparse

from .common import emit, failed, json_evidence_bundle, provider_options, verifier_id_for

_DEBUG_FLAG = re.compile(r"--?debug(=.*)?")
_ROUTER = "tinfoilsh/confidential-model-router"


def _debug_may_be_on(container: dict[str, Any]) -> bool:
    for field in ("secrets", "env", "entrypoint", "command"):
        if not isinstance(container.get(field, []), list):
            raise ValueError(f"invalid container {field}")
    # A bare DEBUG or secret is populated from unmeasured host input.
    if "DEBUG" in container.get("secrets", []):
        return True
    for item in container.get("env", []):
        if item == "DEBUG":
            return True
        if isinstance(item, dict) and "DEBUG" in item:
            if str(item["DEBUG"]).lower() not in ("false", "0"):
                return True
    argv = container.get("entrypoint", []) + container.get("command", [])
    return any(isinstance(arg, str) and _DEBUG_FLAG.fullmatch(arg) for arg in argv)


def router_config_facts(document: bytes, digest: str, spki: str) -> dict[str, Any]:
    """Read only the config covered by the verified digest and channel."""
    envelope = json.loads(document)
    keys = json.loads(base64.b64decode(envelope["crypto_material"], validate=True))
    if [key["data"] for key in keys["items"] if key["id"] == "tls"] != [spki]:
        raise ValueError("document TLS key differs from the verified key")
    entries = [e for e in envelope["collateral"] if e["id"] == "tinfoil-config"]
    if len(entries) != 1 or not entries[0]["data"].get("config_base64"):
        raise ValueError("config bytes unavailable")
    raw = base64.b64decode(entries[0]["data"]["config_base64"], validate=True)
    if "sha256:" + hashlib.sha256(raw).hexdigest() != digest:
        raise ValueError("config differs from the verified digest")
    config = json.loads(raw)
    gpus = config.get("gpus", 0)
    containers = config["containers"]
    if type(gpus) is not int or gpus < 0 or not isinstance(containers, list) or not containers:
        raise ValueError("invalid router GPU count or containers")
    return {
        "router_gpus": gpus,
        "router_debug": any(_debug_may_be_on(c) for c in containers),
    }


def _fingerprint(measurement: dict[str, str]) -> str:
    # The SDK now reports only the registers for this platform.
    if "launch" in measurement:
        return measurement["launch"]
    encoded = json.dumps(measurement, sort_keys=True, separators=(",", ":"))
    return hashlib.sha256(encoded.encode()).hexdigest()


def _verify(host: str, repo: str):
    from tinfoil import EitherPin, EnclaveHTTPClient
    # The public fetch_attestation hook takes the nonce. The SDK's bounded
    # default fetcher is internal, so check its import in the bridge contract.
    from tinfoil._fetch import fetch_document

    document = b""

    def fetch(host: str, nonce: bytes) -> bytes:
        nonlocal document
        document = fetch_document(host, "", nonce)
        return document

    with EnclaveHTTPClient(host, EitherPin(repo, repo), fetch_attestation=fetch) as client:
        return client.ensure_verified(), document


async def verify_tinfoil(request: dict[str, Any]) -> None:
    from tinfoil import AttestationError, ConfigurationError, NetworkError
    from tinfoil.verifier import VerificationError

    provider = "tinfoil"
    origin = request.get("url_origin") or "https://inference.tinfoil.sh"
    host = urlparse(origin if "://" in origin else f"https://{origin}").netloc
    options = provider_options(request)
    repo = options.get("tinfoil_repo") or _ROUTER
    pins = {
        name.removeprefix("tinfoil_accepted_subject:")
        for name in options
        if name.startswith("tinfoil_accepted_subject:")
    }
    try:
        with contextlib.redirect_stdout(sys.stderr):
            report, document = await asyncio.to_thread(_verify, host, repo)
    except NetworkError as exc:
        failed(provider, f"Tinfoil fetch failed: {exc}", failure="evidence_unavailable")
        return
    except (ConfigurationError, AttestationError, VerificationError) as exc:
        failed(provider, f"Tinfoil verification failed: {exc}")
        return

    facts = report.verified_facts
    if facts is None:
        failed(provider, "Tinfoil attestation not verified")
        return
    spki = facts.tls_public_key_fp
    if not spki:
        failed(provider, "Missing verified TLS fingerprint", failure="no_channel_binding")
        return

    config = facts.config
    if config is None:
        identity = {
            "config_repo": facts.config_repo,
            "release_digest": facts.code_digest,
            "release_tag": facts.code_tag,
        }
        subject = f"tinfoil-release:sha256:{facts.code_digest}"
    else:
        digest = "sha256:" + config.digest.removeprefix("sha256:")
        identity = {
            "attestation_format": "v3",
            "config_project": config.name,
            "config_digest": digest,
            "config_registry_id": config.registry_id,
            "runtime_repo": facts.config_repo,
            "runtime_tag": facts.code_tag,
            "runtime_digest": facts.code_digest,
        }
        subject = f"tinfoil-config:{digest}"

    measurements = facts.to_dict()
    if measurements.get("code_measurement"):
        identity["code_fingerprint"] = _fingerprint(measurements["code_measurement"])
    steps = {step.layer: step.status for step in report.steps}
    evidence = json_evidence_bundle(
        {
            **identity,
            "enclave_host": host,
            "enclave_fingerprint": _fingerprint(measurements["enclave_measurement"]),
            "tls_public_key_fp": spki,
            "hpke_public_key": facts.hpke_public_key,
            "security_verified": True,
            "steps": {name: {"status": status, "error": None} for name, status in steps.items()},
            "freshness_expires_at": measurements.get("freshness_expires_at"),
        },
        f"{origin.rstrip('/')}/.well-known/tinfoil-attestation",
    )
    if not repo.split("@", 1)[0].endswith("/confidential-model-router"):
        failed(
            provider, "Expected router scope", failure="provenance_not_accepted", evidence=evidence
        )
        return
    if pins and subject not in pins:
        failed(
            provider,
            "Verified Tinfoil subject missing or absent from accepted_subjects",
            failure="provenance_not_accepted",
            evidence=evidence,
        )
        return

    router_facts = {}
    if config is None:
        print("Tinfoil router config facts unavailable for v2 releases", file=sys.stderr)
    else:
        try:
            router_facts = router_config_facts(document, identity["config_digest"], spki)
        except (ValueError, KeyError, TypeError, AttributeError, RecursionError) as exc:
            print(f"Tinfoil router config facts unavailable: {exc}", file=sys.stderr)
    emit(
        {
            "result": "verified",
            "verifier_id": verifier_id_for(provider),
            "attested_scope": "router",
            "evidence": evidence,
            "channel_bindings": [
                {"type": "tls_spki_sha256", "origin": origin, "spki_sha256": spki}
            ],
            "provider_claims": {
                "trust_boundary": "router",
                "evidence_scope": "router",
                "used_router": True,
                **identity,
                **router_facts,
                "tls_spki_from_report_data": True,
                "verification_steps": steps,
            },
        }
    )
