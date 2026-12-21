"""Shared helpers for the provider-verifier bridge modules."""

from __future__ import annotations

import asyncio
import base64
import hashlib
import hmac
import json
import re
import sys
from collections.abc import Callable
from concurrent.futures import Future
from threading import Thread
from typing import Any

if __package__ == "scripts.provider_verifier":
    from ..dstack_os_image import resolve_os_image
    from ..verifier_dcap import verify_tdx_quote
    from ..verifier_http import ResponseTooLarge, read_bounded_body
else:
    from dstack_os_image import resolve_os_image
    from verifier_dcap import verify_tdx_quote
    from verifier_http import ResponseTooLarge, read_bounded_body

VERIFIER_EXIT_MARGIN_SECONDS = 2

__all__ = [
    "VERIFIER_EXIT_MARGIN_SECONDS",
    "run_optional_io",
    "ResponseTooLarge",
    "emit",
    "verifier_id_for",
    "failed",
    "sha256_json",
    "sha256_json_prefixed",
    "sha256_bytes_prefixed",
    "json_bytes",
    "data_uri",
    "evidence_bundle",
    "json_evidence_bundle",
    "raw_http_item",
    "read_bounded_body",
    "response_content_type",
    "raw_http_bundle_evidence",
    "sha256_base64_key",
    "model_dump",
    "is_uuid_like",
    "provider_options",
    "request_timeout_seconds",
    "allow_stale_tcb",
    "require_accepted_app_id",
    "require_accepted_kms",
    "require_production_os_image",
    "require_tcb_status",
    "tdx_debug_enabled",
    "tdx_session_material",
    "verify_tdx_quote",
    "verified_nras_gpu_claims",
]


async def run_optional_io[T](operation: Callable[[], T]) -> T:
    # The default executor joins its threads on asyncio.run() shutdown. A stalled
    # supplemental request must allow the verifier process to exit on time.
    future: Future[T] = Future()

    def run() -> None:
        if future.set_running_or_notify_cancel():
            try:
                future.set_result(operation())
            except Exception as exc:
                future.set_exception(exc)

    Thread(target=run, daemon=True).start()
    return await asyncio.wrap_future(future)


def emit(obj: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(obj, separators=(",", ":")))


def verifier_id_for(provider: str) -> str:
    if provider == "near-ai":
        return "private-ai-verifier/near-ai-gateway/v1"
    return f"private-ai-verifier/{provider}/v1"


def failed(provider: str, reason: str, **extra: Any) -> None:
    """Report a failed verification.

    `reason` is for the gateway's log and the operator; it may quote whatever
    failed. Receipts and clients never see it: they get the gateway's fixed
    sentence for `failure`, which a caller passes as
    `failure="evidence_unavailable"` at the one operation that fetches the
    evidence, when that operation failed. Without it the gateway says only
    that the upstream was not verified, which is also the answer for evidence
    that arrived malformed and for an exception whose cause is unknown.
    """
    if extra.get("failure") is None:
        extra.pop("failure", None)
    emit(
        {
            "result": "failed",
            "verifier_id": verifier_id_for(provider),
            "reason": reason,
            **extra,
        }
    )


def sha256_json(value: Any) -> str:
    body = json.dumps(value, sort_keys=True, separators=(",", ":"), default=str)
    return hashlib.sha256(body.encode("utf-8")).hexdigest()


def sha256_json_prefixed(value: Any) -> str:
    return f"sha256:{sha256_json(value)}"


def sha256_bytes_prefixed(value: bytes) -> str:
    return f"sha256:{hashlib.sha256(value).hexdigest()}"


def json_bytes(value: Any) -> bytes:
    return json.dumps(value, separators=(",", ":"), default=str).encode("utf-8")


def data_uri(data: bytes, content_type: str) -> str:
    return f"data:{content_type};base64,{base64.b64encode(data).decode('ascii')}"


def evidence_bundle(
    data: bytes,
    source_url: str | None = None,
    content_type: str = "application/octet-stream",
) -> dict[str, Any]:
    bundle = {
        "digest": sha256_bytes_prefixed(data),
        "data": data_uri(data, content_type),
    }
    if source_url:
        bundle["source_url"] = source_url
    return bundle


def json_evidence_bundle(value: Any, source_url: str | None = None) -> dict[str, Any]:
    return evidence_bundle(json_bytes(value), source_url, "application/json")


def raw_http_item(name: str, source_url: str, content_type: str, body: bytes) -> dict[str, Any]:
    return {
        "name": name,
        "source_url": source_url,
        "sha256": sha256_bytes_prefixed(body),
        "content_type": content_type,
        "body": body,
    }


def response_content_type(response: Any) -> str:
    return str(response.headers.get("content-type") or "application/octet-stream")


def raw_http_bundle_evidence(
    items: list[dict[str, Any]],
    *,
    source_url: str | None = None,
) -> dict[str, Any]:
    boundary = "aci-evidence-" + hashlib.sha256(
        b"".join(item["body"] for item in items)
    ).hexdigest()[:24]
    chunks: list[bytes] = []
    for item in items:
        headers = [
            f"--{boundary}",
            f"Content-Type: {item['content_type']}",
            f"Content-Location: {item['source_url']}",
            f"Content-ID: <{item['name']}>",
            f"Digest: sha-256={base64.b64encode(hashlib.sha256(item['body']).digest()).decode('ascii')}",
            "",
            "",
        ]
        chunks.append("\r\n".join(headers).encode("utf-8"))
        chunks.append(item["body"])
        chunks.append(b"\r\n")
    chunks.append(f"--{boundary}--\r\n".encode("utf-8"))
    return evidence_bundle(
        b"".join(chunks),
        source_url,
        f"multipart/mixed;boundary={boundary}",
    )


def sha256_base64_key(value: str) -> str:
    return hashlib.sha256(base64.b64decode(value.strip())).hexdigest()


def model_dump(model: Any) -> dict[str, Any]:
    if hasattr(model, "model_dump"):
        return model.model_dump(mode="json")
    return model.dict()


def is_uuid_like(value: str) -> bool:
    return (
        len(value) == 36
        and value.count("-") == 4
        and all(char == "-" or char in "0123456789abcdefABCDEF" for char in value)
    )


def provider_options(request: dict[str, Any]) -> dict[str, str]:
    value = request.get("provider_options") or {}
    if not isinstance(value, dict):
        raise ValueError("provider_options must be an object")
    return {str(key): str(item) for key, item in value.items()}


def request_timeout_seconds(request: dict[str, Any], default: int) -> int:
    value = request.get("timeout_seconds")
    if value is None:
        return default
    timeout = int(value)
    if timeout <= 0:
        raise ValueError("timeout_seconds must be positive")
    return timeout


def tdx_debug_enabled(quote_bytes: bytes) -> bool:
    """True if a TDX v4 quote's TD runs in debug/untrusted mode.

    TD_ATTRIBUTES is 8 bytes at quote offset 168 (header 48 + body offset 120).
    Byte 0 is the little-endian TUD (TD Under Debug) group; DEBUG is bit 0. Per
    dcap-qvl `validate_td10`, any TUD bit set means the TD is untrusted (CPU state
    and private memory are accessible to the host), so we reject a non-zero TUD
    byte. (The previous big-endian `int(hex) & 1` read byte 7 and missed it.)
    """
    td_attributes = quote_bytes[48 + 120 : 48 + 128]
    if len(td_attributes) != 8:
        raise ValueError(f"invalid TDX td_attributes length: {len(td_attributes)}")
    return td_attributes[0] != 0


def allow_stale_tcb(options: dict[str, str]) -> bool:
    """True when the gateway's static config admits a stale, non-revoked TCB."""
    return options.get("allow_stale_tcb") == "true"


def require_tcb_status(status: Any, allow_stale: bool) -> str:
    """Return a verified quote's TCB status if policy accepts it, else raise.

    Only `UpToDate` passes. `allow_stale` admits any reported status except `Revoked`.
    """
    if not isinstance(status, str) or not status:
        raise ValueError("verified quote reports no TCB status")
    if status != "UpToDate" and (not allow_stale or status == "Revoked"):
        raise ValueError(f"platform TCB status is {status}, not UpToDate")
    return status


ACCEPTED_KMS_ROOT_CA_OPTION = "accepted_dstack_kms_root_ca_public_key:"


def require_accepted_kms(key_provider_info: Any, options: dict[str, str]) -> str:
    """Return the attested KMS root CA public key if the static allowlist has it, else raise.

    `key_provider_info` is the verified `app_info` field: hex of the measured
    `key-provider` event payload, `{"name":"kms","id":"<DER SPKI hex>"}`.
    """
    accepted = {
        key[len(ACCEPTED_KMS_ROOT_CA_OPTION):]
        for key, value in options.items()
        if key.startswith(ACCEPTED_KMS_ROOT_CA_OPTION) and value == "true"
    }
    if not accepted:
        raise ValueError("gateway config accepts no KMS root CA public keys")
    if not isinstance(key_provider_info, str) or not key_provider_info:
        raise ValueError("verified boot reports no key provider")
    try:
        provider = json.loads(bytes.fromhex(key_provider_info))
    except ValueError as exc:
        raise ValueError(f"verified key provider info is not hex-encoded JSON: {exc}") from None
    if not isinstance(provider, dict) or provider.get("name") != "kms":
        name = provider.get("name") if isinstance(provider, dict) else None
        raise ValueError(f"key provider is {name!r}, not a KMS")
    root_ca = provider.get("id")
    if not isinstance(root_ca, str) or root_ca not in accepted:
        raise ValueError(f"KMS root CA public key {root_ca!r} is not accepted")
    return root_ca


ACCEPTED_APP_ID_OPTION = "accepted_dstack_app_id:"
APP_IDS_ENFORCED_OPTION = "accepted_dstack_app_ids_enforced"


def require_accepted_app_id(app_id: Any, kms_root_ca: str, options: dict[str, str]) -> str:
    """Return the attested dstack app ID if the static allowlist accepts it under this KMS, else raise.

    `app_id` is the verified `app_info` field: hex of the measured `app-id`
    event. Without `accepted_dstack_app_ids` in the gateway config any app ID
    passes; an empty allowlist rejects every app.
    """
    if not isinstance(app_id, str) or not app_id:
        raise ValueError("verified boot reports no app ID")
    if options.get(APP_IDS_ENFORCED_OPTION) != "true":
        return app_id
    accepted = {
        key[len(ACCEPTED_APP_ID_OPTION):]
        for key, value in options.items()
        if key.startswith(ACCEPTED_APP_ID_OPTION) and value == "true"
    }
    if not accepted:
        raise ValueError("gateway config accepts no dstack app IDs")
    if f"{kms_root_ca}:{app_id}" not in accepted:
        raise ValueError(f"dstack app ID {app_id!r} is not accepted for its KMS")
    return app_id


def require_production_os_image(os_image_hash: Any) -> dict[str, Any]:
    """Resolve an attested dstack OS image hash and require a production build.

    A dev build gives the host an operator shell (SSH, serial console). A hash
    that does not resolve to a published release cannot be classified.
    """
    image = resolve_os_image(os_image_hash) if os_image_hash else None
    if image is None:
        raise ValueError(
            f"dstack OS image {os_image_hash or '(none)'} does not resolve to a published release"
        )
    if image.get("is_dev") is not False:
        raise ValueError(
            f"dstack OS image {os_image_hash} is a dev build (version {image.get('version')})"
        )
    return image


_NONCE_HEX_RE = re.compile(r"^[0-9a-f]{64}$")


def verified_nras_gpu_claims(
    gpu_result: Any, gpu_nonce: str, label: str
) -> tuple[list[str], int]:
    """Signed GPU models and count from a ``secretvm.verify`` NRAS result.

    Gates on the NRAS-signed report, never on the unsigned request payload: the
    overall result must be true, the signed nonce must equal ``gpu_nonce``, and
    every per-GPU report must verify that nonce. ``label`` prefixes errors.
    """
    report = getattr(gpu_result, "report", None)
    if not isinstance(report, dict):
        raise ValueError(f"{label} NRAS result is missing its signed report")
    if report.get("overall_result") is not True:
        raise ValueError(f"{label} NRAS signed overall attestation result is not true")
    verified_nonce = str(report.get("nonce") or "").lower()
    if not _NONCE_HEX_RE.fullmatch(verified_nonce) or not hmac.compare_digest(
        verified_nonce, gpu_nonce
    ):
        raise ValueError(f"{label} NRAS nonce does not match the CPU-bound GPU nonce")

    gpu_reports = report.get("gpus")
    if not isinstance(gpu_reports, dict) or not gpu_reports:
        raise ValueError(f"{label} NRAS result contains no signed per-GPU reports")
    models: set[str] = set()
    for gpu_id, gpu_report in gpu_reports.items():
        if not isinstance(gpu_report, dict):
            raise ValueError(f"{label} NRAS report for GPU {gpu_id!r} is malformed")
        if gpu_report.get("attestation_report_nonce_match") is not True:
            raise ValueError(f"{label} NRAS report for GPU {gpu_id!r} does not verify the nonce")
        model = gpu_report.get("model")
        if isinstance(model, str) and model:
            models.add(model)
    return sorted(models), len(gpu_reports)


def tdx_session_material(quote: bytes | str) -> dict[str, Any]:
    """Project an already authenticated quote; parsing adds no verification.

    These ASCII-only fields have the same sorted JSON encoding as JCS. Unknown
    report forms or malformed input leave the adapter evidence-sensitive.
    """
    import dcap_qvl

    try:
        quote_bytes = bytes.fromhex(quote) if isinstance(quote, str) else quote
        report = dcap_qvl.Quote.parse(quote_bytes).report
        if isinstance(report, dcap_qvl.TdReport15):
            report_format = "td15"
        elif isinstance(report, dcap_qvl.TdReport10):
            report_format = "td10"
        else:
            return {}
        fields = [
            "tee_tcb_svn", "mr_seam", "mr_signer_seam", "seam_attributes",
            "td_attributes", "xfam", "mr_td", "mr_config_id", "mr_owner",
            "mr_owner_config", "rt_mr0", "rt_mr1", "rt_mr2", "rt_mr3",
        ]
        if report_format == "td15":
            fields += ["tee_tcb_svn2", "mr_service_td"]
        material = {"report_format": report_format}
        material.update({name: getattr(report, name).hex() for name in fields})
        return {"tdx_report": material, "tdx_report_sha256": sha256_json_prefixed(material)}
    except (ValueError, TypeError, AttributeError):
        return {}
