"""Tinfoil provider verification."""

from __future__ import annotations

import asyncio
import base64
import contextlib
import gzip
import hashlib
import re
import sys
from secrets import token_hex
from typing import Any

from .common import emit, failed, json_evidence_bundle, provider_options, verifier_id_for

_DEBUG_FLAG = re.compile(r"--?debug(=.*)?")
_CONFIG_HASH = re.compile(r"(?:^| )tinfoil-config-hash=([0-9a-f]{64})(?= |$)")


def tinfoil_report_data(raw: dict[str, Any], intel_quote: str) -> bytes:
    fmt = raw.get("format", "")
    if raw.get("body"):
        body = gzip.decompress(base64.b64decode(raw["body"]))
    else:
        body = bytes.fromhex(intel_quote)
    if "sev-snp" in fmt:
        report_data = body[0x50:0x90]
    elif "tdx" in fmt:
        report_data = body[48 + 520 : 48 + 584]
    else:
        raise ValueError(f"unsupported Tinfoil attestation format: {fmt!r}")
    if len(report_data) != 64:
        raise ValueError(f"invalid Tinfoil report_data length: {len(report_data)}")
    return report_data


def verified_release_predicate(doc: Any) -> dict[str, Any]:
    """The Sigstore predicate of the release the SDK just verified.

    The SDK checks this statement but returns only its measurement, so read it
    again by digest (normally from the SDK's cache) under the same policy.
    """
    from tinfoil.github import fetch_attestation_bundle
    from tinfoil.sigstore import _verify_dsse_bundle

    bundle = fetch_attestation_bundle(doc.config_repo, doc.release_digest)
    statement = _verify_dsse_bundle(
        bundle, doc.release_digest, doc.config_repo, doc.release_tag
    )
    return statement["predicate"]


def router_config_facts(predicate: dict[str, Any], registers: list[str]) -> dict[str, Any]:
    """GPU count and debug state from the router's measured `tinfoil-config.yml`.

    The config counts only when the predicate carries the verified measurement
    and the config hashes to the `tinfoil-config-hash` in its measured cmdline.
    """
    import yaml

    tdx = predicate.get("tdx_measurement") or {}
    if [predicate.get("snp_measurement"), tdx.get("rtmr1"), tdx.get("rtmr2")] != list(
        registers
    ):
        raise ValueError("release predicate does not carry the verified measurement")
    config_bytes = base64.b64decode(predicate["config"], validate=True)
    measured = _CONFIG_HASH.search(predicate["cmdline"])
    if not measured or measured.group(1) != hashlib.sha256(config_bytes).hexdigest():
        raise ValueError("release config does not match the measured tinfoil-config-hash")
    config = yaml.safe_load(config_bytes)
    gpus = config.get("gpus", 0)
    if type(gpus) is not int:
        raise ValueError(f"unexpected gpus value in router config: {gpus!r}")
    return {
        "router_gpus": gpus,
        "router_debug": any(_debug_may_be_on(c) for c in config.get("containers") or []),
    }


def _debug_may_be_on(container: dict[str, Any]) -> bool:
    # The router enables debug from a true DEBUG env value or a -debug flag. A
    # DEBUG named without a value, or as a secret, is filled from unmeasured
    # host input, so it counts as on.
    if "DEBUG" in (container.get("secrets") or []):
        return True
    for item in container.get("env") or []:
        if item == "DEBUG":
            return True
        if isinstance(item, dict) and "DEBUG" in item:
            if str(item["DEBUG"]).lower() not in ("false", "0"):
                return True
    argv = (container.get("entrypoint") or []) + (container.get("command") or [])
    return any(isinstance(arg, str) and _DEBUG_FLAG.fullmatch(arg) for arg in argv)


async def verify_tinfoil(request: dict[str, Any]) -> None:
    # Verify with Tinfoil's official Python verifier. It performs the full reference
    # chain that our previous hand-rolled SEV-SNP path skipped: the AMD report
    # signature + VCEK->ASK->ARK certificate chain and policy/TCB (or DCAP for TDX),
    # Sigstore-verified code-measurement provenance bound to the GitHub repo and
    # release tag, and the TLS public-key binding. The verified TLS key
    # fingerprint (report_data[0:32]) is returned as the enforceable channel binding.
    from urllib.parse import urlparse

    from tinfoil import SecureClient

    provider = "tinfoil"
    # One identity for both outcomes: the failed() helper defaults to
    # verifier_id_for(), and the verified emit must use the same id, or
    # downstream consumers grouping sessions/receipts by verifier_id see
    # two identities for the same adapter.
    verifier_id = verifier_id_for(provider)
    url_origin = request.get("url_origin") or "https://inference.tinfoil.sh"
    parsed = urlparse(url_origin if "://" in url_origin else f"https://{url_origin}")
    enclave_host = parsed.netloc or parsed.path
    attestation_url = f"{url_origin.rstrip('/')}/.well-known/tinfoil-attestation"
    options = provider_options(request)
    repo = options.get("tinfoil_repo") or "tinfoilsh/confidential-model-router"
    accepted_releases = {
        name.removeprefix("tinfoil_accepted_subject:")
        for name in options
        if name.startswith("tinfoil_accepted_subject:")
    }

    def _verify():
        # The bridge never sends inference through this client. Keep its
        # unused prompt-cache secret in memory instead of persisting one.
        client = SecureClient(
            enclave=enclave_host, repo=repo, user_cache_secret=token_hex(32)
        )
        client.verify()
        return client.get_verification_document()

    try:
        with contextlib.redirect_stdout(sys.stderr):
            doc = await asyncio.to_thread(_verify)
    except Exception as exc:
        failed(provider, f"Tinfoil verification failed: {exc}", verifier_id=verifier_id)
        return

    steps = {
        name: {
            "status": getattr(state, "status", None),
            "error": getattr(state, "error", None),
        }
        for name, state in (doc.steps or {}).items()
    }
    evidence_doc = {
        "config_repo": doc.config_repo,
        "enclave_host": doc.enclave_host,
        "release_tag": doc.release_tag,
        "release_digest": doc.release_digest,
        "code_fingerprint": doc.code_fingerprint,
        "enclave_fingerprint": doc.enclave_fingerprint,
        "tls_public_key_fp": doc.tls_public_key,
        "hpke_public_key": doc.hpke_public_key,
        "security_verified": doc.security_verified,
        "steps": steps,
    }
    evidence = json_evidence_bundle(evidence_doc, attestation_url)

    if not doc.security_verified:
        failed(
            provider,
            "Tinfoil attestation not verified",
            evidence=evidence,
            verifier_id=verifier_id,
        )
        return
    spki = doc.tls_public_key
    if not spki:
        failed(
            provider,
            "Tinfoil verification returned no TLS public key fingerprint",
            failure="no_channel_binding",
            evidence=evidence,
            verifier_id=verifier_id,
        )
        return

    used_router = bool(getattr(doc, "selected_router_endpoint", "")) or repo.endswith(
        "confidential-model-router"
    )
    # Tinfoil is a router upstream: we request the router attestation (the
    # confidential-model-router enclave) explicitly rather than inferring the
    # scope from the response. The verified channel is that router enclave,
    # shared by every model, so the attested session is per router (like NEAR
    # AI) and the served model is recorded on the receipt, not in the session.
    # Fail closed if the verification was not router-scoped, so a non-router
    # deployment can never be treated as one channel for many models.
    if not used_router:
        failed(
            provider,
            "Tinfoil verification was not router-scoped; expected the "
            f"confidential-model-router enclave (repo={repo!r})",
            failure="provenance_not_accepted",
            evidence=evidence,
            verifier_id=verifier_id,
        )
        return
    if accepted_releases and (
        not doc.release_digest
        or f"tinfoil-release:sha256:{doc.release_digest.lower()}" not in accepted_releases
    ):
        failed(
            provider,
            "Verified Tinfoil release digest is missing or absent from accepted_subjects",
            failure="provenance_not_accepted",
            evidence=evidence,
            verifier_id=verifier_id,
        )
        return

    def _router_facts() -> dict[str, Any]:
        return router_config_facts(
            verified_release_predicate(doc), doc.code_measurement.registers
        )

    # Without these facts the session leaves no_unattested_accelerators unknown.
    try:
        with contextlib.redirect_stdout(sys.stderr):
            router_facts = await asyncio.to_thread(_router_facts)
    except Exception as exc:
        print(f"Tinfoil router config facts unavailable: {exc}", file=sys.stderr)
        router_facts = {}
    emit(
        {
            "result": "verified",
            "verifier_id": verifier_id,
            "attested_scope": "router",
            "evidence": evidence,
            "channel_bindings": [
                {
                    "type": "tls_spki_sha256",
                    "origin": request.get("url_origin"),
                    "spki_sha256": spki,
                }
            ],
            "provider_claims": {
                # Router channel scope — model-independent. The served model is
                # deliberately NOT folded in: it would split one verified channel
                # into a session per model, and it is recorded on the receipt.
                "trust_boundary": "router",
                "evidence_scope": "router",
                "used_router": True,
                "config_repo": doc.config_repo,
                "release_digest": doc.release_digest,
                **({"release_tag": doc.release_tag} if doc.release_tag else {}),
                "code_fingerprint": doc.code_fingerprint,
                # From the release's measured tinfoil-config.yml.
                **router_facts,
                "tls_spki_from_report_data": True,
                "verification_steps": {k: v["status"] for k, v in steps.items()},
                # NOTE: we deliberately do NOT emit a `tcb_status` here. Tinfoil's
                # official verifier (SecureClient.verify) owns the TCB gate as part
                # of security_verified, but exposes no separable TcbStatus, so there
                # is no raw collateral value to surface. The session layer records a
                # verifier-derived tcb_up_to_date claim for Tinfoil instead of
                # fabricating a hardware-proven "UpToDate" status.
            },
        }
    )

