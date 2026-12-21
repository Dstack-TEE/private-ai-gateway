"""Tinfoil router verification with nonce-bound attestation documents."""

from __future__ import annotations

import asyncio
import base64
import contextlib
import hashlib
import json
import re
import sys
from datetime import datetime, timezone
from typing import Any
from urllib.parse import urlparse

from .accepted_releases import GITHUB_ACTIONS_ISSUER, fetch as fetch_https, trust_root_verifier
from .common import (
    VERIFIER_EXIT_MARGIN_SECONDS,
    emit,
    failed,
    json_evidence_bundle,
    provider_options,
    request_timeout_seconds,
    run_optional_io,
    verifier_id_for,
)

ROUTER_FACTS_TIMEOUT_SECONDS = 10

_DEBUG_FLAG = re.compile(r"--?debug(=.*)?")
_CONFIG_HASH = re.compile(r"(?:^| )tinfoil-config-hash=([0-9a-f]{64})(?= |$)")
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
    return _config_facts(json.loads(raw))


def _release_facts(document: bytes, facts: Any) -> dict[str, Any]:
    """Reverify the exact release bundle before reading its measured YAML."""
    import yaml
    from cryptography import x509
    from sigstore.models import Bundle
    from sigstore.verify import policy

    if facts.config_repo != _ROUTER or not facts.code_tag or not facts.code_digest:
        raise ValueError("expected a tagged router release")
    entries = [e for e in json.loads(document)["collateral"] if e["id"] == "code"]
    if len(entries) != 1:
        raise ValueError("missing or ambiguous code collateral")
    bundle = Bundle.from_json(json.dumps(entries[0]["data"]["sigstore_bundle"]))
    repo = f"https://github.com/{_ROUTER}"
    ref = f"refs/tags/{facts.code_tag}"
    # Match the SDK's single workflow filename and exact tag in the URI SAN.
    sans = bundle.signing_certificate.extensions.get_extension_for_class(
        x509.SubjectAlternativeName
    ).value.get_values_for_type(x509.UniformResourceIdentifier)
    workflow = re.escape(f"{repo}/.github/workflows/") + r"[^/@]+@" + re.escape(ref)
    if not any(re.fullmatch(workflow, san) for san in sans):
        raise ValueError("unexpected router release workflow")
    wanted = policy.AllOf([
        policy.OIDCIssuerV2(GITHUB_ACTIONS_ISSUER),
        policy.OIDCRunnerEnvironment("github-hosted"),
        policy.OIDCSourceRepositoryURI(repo),
        policy.OIDCSourceRepositoryRef(ref),
    ])
    media_type, payload = trust_root_verifier().verify_dsse(bundle, wanted)
    if media_type != "application/vnd.in-toto+json":
        raise ValueError("unexpected release payload type")
    statement = json.loads(payload)
    if (
        statement["_type"] != "https://in-toto.io/Statement/v1"
        or statement["predicateType"] != "https://tinfoil.sh/predicate/snp-tdx-multiplatform/v1"
        or len(statement["subject"]) != 1
        or statement["subject"][0]["digest"]["sha256"] != facts.code_digest
    ):
        raise ValueError("unexpected release statement or digest")
    predicate = statement["predicate"]
    # VerifiedFacts carries only the registers for the verified platform.
    measurement = facts.to_dict()["code_measurement"]
    if measurement["platform"] == "sev-snp":
        matches = measurement["launch"] == predicate["snp_measurement"]
    elif measurement["platform"] == "tdx":
        matches = all(
            measurement[key] == predicate["tdx_measurement"][key] for key in ("rtmr1", "rtmr2")
        )
    else:
        raise ValueError("unsupported router platform")
    if not matches:
        raise ValueError("release measurement mismatch")
    raw = base64.b64decode(predicate["config"], validate=True)
    measured = _CONFIG_HASH.search(predicate["cmdline"])
    if not measured or measured.group(1) != hashlib.sha256(raw).hexdigest():
        raise ValueError("release config differs from measured tinfoil-config-hash")
    return _config_facts(yaml.safe_load(raw))


def _config_facts(config: dict[str, Any]) -> dict[str, Any]:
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

    document = b""

    def fetch(host: str, nonce: bytes) -> bytes:
        nonlocal document
        url = f"https://{host}/.well-known/tinfoil-attestation?nonce={nonce.hex()}"
        document = fetch_https(url, timeout=30, limit=32 << 20)
        return document

    with EnclaveHTTPClient(host, EitherPin(repo, repo), fetch_attestation=fetch) as client:
        return client.ensure_verified(), document


async def verify_tinfoil(request: dict[str, Any]) -> None:
    from tinfoil import AttestationError, ConfigurationError, NetworkError
    from tinfoil.verifier import VerificationError

    loop = asyncio.get_running_loop()
    verifier_deadline = loop.time() + request_timeout_seconds(request, 60) - VERIFIER_EXIT_MARGIN_SECONDS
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
    warning = None
    try:
        if config is None:
            now = loop.time()
            if now >= verifier_deadline:
                raise TimeoutError
            async with asyncio.timeout_at(min(now + ROUTER_FACTS_TIMEOUT_SECONDS, verifier_deadline)):
                router_facts = await run_optional_io(lambda: _release_facts(document, facts))
        else:
            router_facts = router_config_facts(document, identity["config_digest"], spki)
    except TimeoutError:
        warning = "Tinfoil router config facts unavailable: timed out"
    except Exception as exc:  # Optional facts fail closed even on Sigstore or YAML errors.
        warning = f"Tinfoil router config facts unavailable: {exc}"
    if warning:
        print(warning, file=sys.stderr)

    deadline = facts.freshness_expires_at
    if deadline is None or deadline <= datetime.now(timezone.utc):
        failed(provider, "Missing or expired Tinfoil freshness deadline")
        return
    emit(
        {
            "result": "verified",
            **({"warning": warning} if warning else {}),
            "verifier_id": verifier_id_for(provider),
            "attested_scope": "router",
            "freshness_expires_at": int(deadline.timestamp()),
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
