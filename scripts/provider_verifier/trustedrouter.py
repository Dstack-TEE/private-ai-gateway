"""TrustedRouter provider verification: Google Cloud Confidential Space gateway.

TrustedRouter serves an OpenAI-compatible gateway (``quill-cloud-proxy``)
inside Google Cloud Confidential Space (Intel TDX / AMD SEV-SNP) and exposes a
fresh, nonce-bound Google-signed OIDC RS256 attestation JWT at
``GET {origin}/attestation?nonce=<64 hex>``.

This adapter verifies the **gateway** trust boundary (router scope):

1. requires at least one operator-configured container image digest pin
   (``gcp-cs-image:sha256:<64 lowercase hex>``) and one of the two TEE-only
   origins, ``https://api.confidential.trustedrouter.com`` or
   ``https://api.trusted.trustedrouter.com``;
2. opens one WebPKI-verified HTTPS connection to ``{origin}``, reads the peer
   TLS leaf certificate on that socket, and fetches
   ``GET /attestation?nonce=<fresh 32-byte hex>`` over the same connection
   with redirects disabled;
3. fetches Google Confidential Space OIDC discovery metadata and JWKS from
   pinned Google hosts (redirects disabled, bounded reads);
4. verifies the RS256 JWT signature against Google's JWKS, rejects unsupported
   algorithms or ``crit`` headers, and validates ``exp`` and ``nbf``;
5. requires ``iss == "https://confidentialcomputing.googleapis.com"``,
   ``aud`` containing ``"quill-cloud"``, ``swname == "CONFIDENTIAL_SPACE"``,
   ``secboot == true``, ``dbgstat == "disabled-since-boot"``, and a supported
   confidential hardware model with memory integrity protection
   (``GCP_INTEL_TDX`` or ``GCP_AMD_SEV_SNP``; plain SEV and SEV-ES are rejected);
6. rejects a ``Revoked`` ``tdx.gcp_attester_tcb_status`` when reported and
   preserves the reported status for tri-state session claims;
7. requires ``submods.container.image_digest`` to match an operator pin in
   ``accepted_subjects``;
8. requires ``eat_nonce`` to commit to both the fresh challenge nonce and the
   SHA-256 of the peer TLS leaf certificate observed on the attestation
   connection; and
9. derives ``tls_spki_sha256`` from that exact attested leaf certificate and
   emits it as the ``router``-scoped channel binding the gateway pins on every
   forwarded request.

The gateway attestation proves the TrustedRouter router workload and its TLS
channel; it does not independently attest downstream model providers or GPUs.
See ``docs/providers/trustedrouter/verification.md``.
"""

from __future__ import annotations

import asyncio
import base64
import hashlib
import hmac
import http.client
import json
import re
import secrets
import ssl
import time
from dataclasses import dataclass
from typing import Any
from urllib.parse import urlsplit

import requests
from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import padding, rsa
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from cryptography.x509 import load_der_x509_certificate

from .common import (
    ResponseTooLarge,
    emit,
    failed,
    provider_options,
    raw_http_bundle_evidence,
    raw_http_item,
    read_bounded_body,
    request_timeout_seconds,
    response_content_type,
    verifier_id_for,
)

PROVIDER = "trustedrouter"
ATTESTATION_PATH = "/attestation"
GCP_ISSUER = "https://confidentialcomputing.googleapis.com"
GCP_OIDC_CONFIG_URL = f"{GCP_ISSUER}/.well-known/openid-configuration"
ALLOWED_JWKS_HOSTS = frozenset(
    {
        "www.googleapis.com",
        "confidentialcomputing.googleapis.com",
    }
)
DEFAULT_AUDIENCE = "quill-cloud"
EXPECTED_SWNAME = "CONFIDENTIAL_SPACE"
EXPECTED_DBGSTAT = "disabled-since-boot"
# Only these hostnames enforce a TEE-only downstream floor inside the measured
# enclave. api.trustedrouter.com can route to non-TEE providers.
ALLOWED_HOSTS = frozenset(
    {
        "api.confidential.trustedrouter.com",
        "api.trusted.trustedrouter.com",
    }
)
SUPPORTED_HWMODELS = frozenset(
    {
        "GCP_INTEL_TDX",
        "GCP_AMD_SEV_SNP",
    }
)
REJECTED_TCB_STATUSES = frozenset({"revoked"})
SUBJECT_PREFIX = "gcp-cs-image:"
ACCEPTED_SUBJECT_OPTION = "trustedrouter_accepted_subject:"

MAX_ATTESTATION_BYTES = 128 * 1024
MAX_OIDC_CONFIG_BYTES = 64 * 1024
MAX_JWKS_BYTES = 256 * 1024
CLOCK_SKEW_SECONDS = 60

_IMAGE_DIGEST_RE = re.compile(r"^sha256:[0-9a-f]{64}$")
_SUBJECT_PIN_RE = re.compile(r"^gcp-cs-image:sha256:[0-9a-f]{64}$")


@dataclass(frozen=True)
class _Endpoint:
    origin: str
    host: str
    port: int


# --------------------------------------------------------------------------
# Pure helpers (unit-tested directly)
# --------------------------------------------------------------------------


def parse_origin(value: Any) -> _Endpoint:
    if not isinstance(value, str) or not value:
        raise ValueError("trustedrouter upstream is missing url_origin")
    parsed = urlsplit(value)
    if parsed.scheme != "https":
        raise ValueError("trustedrouter upstream origin must be https")
    if parsed.username is not None or parsed.password is not None:
        raise ValueError("trustedrouter upstream origin must not contain userinfo")
    if parsed.hostname is None:
        raise ValueError("trustedrouter upstream origin must include a host")
    if parsed.path not in ("", "/"):
        raise ValueError("trustedrouter upstream origin must not include a path")
    if parsed.query or parsed.fragment:
        raise ValueError("trustedrouter upstream origin must not include a query or fragment")
    try:
        port = parsed.port or 443
    except ValueError as exc:
        raise ValueError("trustedrouter upstream origin has an invalid port") from exc
    if parsed.hostname not in ALLOWED_HOSTS or port != 443:
        raise ValueError(
            "trustedrouter upstream origin must be one of "
            + ", ".join(f"https://{host}" for host in sorted(ALLOWED_HOSTS))
        )
    return _Endpoint(origin=f"https://{parsed.hostname}", host=parsed.hostname, port=port)


def accepted_subjects(options: dict[str, str]) -> set[str]:
    pins: set[str] = set()
    for key, value in options.items():
        if key.startswith(ACCEPTED_SUBJECT_OPTION) and value == "true":
            pin = key[len(ACCEPTED_SUBJECT_OPTION) :].lower()
            if not _SUBJECT_PIN_RE.fullmatch(pin):
                raise ValueError(
                    f"trustedrouter accepted_subjects entry {pin!r} must be "
                    "gcp-cs-image:sha256:<64 lowercase hex>"
                )
            pins.add(pin)
    return pins


def validate_jwks_uri(jwks_uri: Any) -> str:
    if not isinstance(jwks_uri, str) or not jwks_uri:
        raise ValueError("GCP OIDC metadata is missing jwks_uri")
    parsed = urlsplit(jwks_uri)
    if parsed.scheme != "https":
        raise ValueError(f"GCP jwks_uri must use https://, got {jwks_uri!r}")
    if parsed.username is not None or parsed.password is not None:
        raise ValueError("GCP jwks_uri must not contain userinfo")
    if parsed.query or parsed.fragment:
        raise ValueError("GCP jwks_uri must not contain a query or fragment")
    host = (parsed.hostname or "").lower()
    if host not in ALLOWED_JWKS_HOSTS:
        raise ValueError(f"GCP jwks_uri host {host!r} is not in allowed Google JWKS hosts")
    if parsed.port not in (None, 443):
        raise ValueError(f"GCP jwks_uri uses non-standard port {parsed.port!r}")
    return jwks_uri


def _b64url_decode(segment: str) -> bytes:
    if not segment:
        raise ValueError("empty base64url segment")
    padded = segment + "=" * (-len(segment) % 4)
    return base64.urlsafe_b64decode(padded.encode("ascii"))


def parse_jwt(token_bytes: bytes) -> tuple[dict[str, Any], dict[str, Any], bytes, bytes]:
    try:
        text = token_bytes.decode("ascii").strip()
    except UnicodeDecodeError as exc:
        raise ValueError(f"trustedrouter attestation JWT is not ASCII: {exc}") from exc
    parts = text.split(".")
    if len(parts) != 3 or any(not part for part in parts):
        raise ValueError(f"trustedrouter attestation must have 3 JWT segments, got {len(parts)}")
    header_b64, payload_b64, sig_b64 = parts
    try:
        header = json.loads(_b64url_decode(header_b64))
        payload = json.loads(_b64url_decode(payload_b64))
        signature = _b64url_decode(sig_b64)
    except (ValueError, UnicodeError) as exc:
        raise ValueError(f"trustedrouter attestation JWT is malformed: {exc}") from exc
    if not isinstance(header, dict) or not isinstance(payload, dict):
        raise ValueError("trustedrouter attestation JWT header and payload must be JSON objects")
    signing_input = f"{header_b64}.{payload_b64}".encode("ascii")
    return header, payload, signing_input, signature


def verify_rs256_signature(
    jwks: dict[str, Any],
    header: dict[str, Any],
    signing_input: bytes,
    signature: bytes,
) -> str:
    if header.get("alg") != "RS256":
        raise ValueError(f"unsupported JWT alg {header.get('alg')!r}; expected RS256")
    if "crit" in header:
        raise ValueError(f"unsupported JWT critical header parameter(s): {header['crit']!r}")
    kid = header.get("kid")
    if not isinstance(kid, str) or not kid:
        raise ValueError("JWT header kid must be a non-empty string")
    keys = jwks.get("keys")
    if not isinstance(keys, list) or any(not isinstance(item, dict) for item in keys):
        raise ValueError("Google Confidential Space JWKS keys must be a list of objects")

    matching = next((item for item in keys if item.get("kid") == kid), None)
    if matching is None:
        raise ValueError(f"no JWK with kid={kid!r} in Google Confidential Space JWKS")
    if matching.get("kty") != "RSA":
        raise ValueError(f"expected RSA JWK for kid={kid!r}, got {matching.get('kty')!r}")
    if matching.get("alg") not in (None, "RS256"):
        raise ValueError(f"unexpected JWK alg {matching.get('alg')!r} for kid={kid!r}")
    if matching.get("use") not in (None, "sig"):
        raise ValueError(f"unexpected JWK use {matching.get('use')!r} for kid={kid!r}")

    modulus = matching.get("n")
    exponent = matching.get("e")
    if not isinstance(modulus, str) or not isinstance(exponent, str):
        raise ValueError("RSA JWK is missing n or e")
    try:
        n_int = int.from_bytes(_b64url_decode(modulus), "big")
        e_int = int.from_bytes(_b64url_decode(exponent), "big")
        public_key = rsa.RSAPublicNumbers(e=e_int, n=n_int).public_key()
    except (ValueError, UnicodeError) as exc:
        raise ValueError(f"malformed RSA JWK: {exc}") from exc
    if public_key.key_size < 2048:
        raise ValueError(f"RSA JWK key size {public_key.key_size} is below 2048 bits")

    try:
        public_key.verify(signature, signing_input, padding.PKCS1v15(), hashes.SHA256())
    except InvalidSignature as exc:
        raise ValueError("Google Confidential Space JWT RS256 signature verification failed") from exc
    return kid


def cert_hashes(cert_der: bytes) -> tuple[str, str]:
    """Return ``(leaf_cert_sha256_hex, spki_sha256_hex)`` for a DER X.509 certificate."""
    if not cert_der:
        raise ValueError("peer TLS leaf certificate is empty")
    cert = load_der_x509_certificate(cert_der)
    spki = cert.public_key().public_bytes(Encoding.DER, PublicFormat.SubjectPublicKeyInfo)
    return hashlib.sha256(cert_der).hexdigest().lower(), hashlib.sha256(spki).hexdigest().lower()


def _string_list_claim(claims: dict[str, Any], field: str) -> list[str]:
    value = claims.get(field)
    if isinstance(value, str):
        return [value]
    if isinstance(value, list) and all(isinstance(item, str) for item in value):
        return list(value)
    raise ValueError(f"JWT claim {field!r} must be a string or list of strings")


def _safe_contains(candidates: list[str], target: str) -> bool:
    return any(hmac.compare_digest(candidate, target) for candidate in candidates)


# --------------------------------------------------------------------------
# I/O and clock seams (replaced by the hermetic soundness tests)
# --------------------------------------------------------------------------


def current_time() -> int:
    return int(time.time())


def fetch_attestation(host: str, port: int, nonce: str, timeout: int) -> tuple[bytes, str, bytes]:
    """Fetch ``/attestation?nonce=<nonce>`` and the peer TLS leaf DER on one connection."""
    context = ssl.create_default_context()
    conn = http.client.HTTPSConnection(host, port, timeout=timeout, context=context)
    try:
        conn.connect()
        tls_sock = conn.sock
        if not isinstance(tls_sock, ssl.SSLSocket):
            raise RuntimeError("trustedrouter connection did not establish TLS")
        peer_cert_der = tls_sock.getpeercert(binary_form=True)
        if not isinstance(peer_cert_der, bytes) or not peer_cert_der:
            raise RuntimeError("trustedrouter TLS endpoint returned no peer certificate")

        conn.request(
            "GET",
            f"{ATTESTATION_PATH}?nonce={nonce}",
            headers={"Accept": "application/jwt, */*", "Connection": "close"},
        )
        if conn.sock is not tls_sock:
            raise RuntimeError("trustedrouter attestation request did not share the TLS socket")
        response = conn.getresponse()
        if response.status != 200:
            raise RuntimeError(
                f"trustedrouter {ATTESTATION_PATH} returned HTTP {response.status}, expected 200"
            )
        body = response.read(MAX_ATTESTATION_BYTES + 1)
        if not body or not body.strip():
            raise ValueError("trustedrouter attestation response body is empty")
        if len(body) > MAX_ATTESTATION_BYTES:
            raise ResponseTooLarge(
                f"trustedrouter attestation response exceeds {MAX_ATTESTATION_BYTES} bytes"
            )
        content_type = str(response.getheader("content-type") or "application/jwt")
        return body, content_type, peer_cert_der
    finally:
        conn.close()


def fetch_gcp_jwks(timeout: int) -> tuple[bytes, str, str]:
    """Discover and fetch Google Confidential Space JWKS over HTTPS with host pinning."""
    with requests.get(
        GCP_OIDC_CONFIG_URL,
        timeout=timeout,
        verify=True,
        allow_redirects=False,
        stream=True,
    ) as config_response:
        if config_response.status_code != 200:
            raise RuntimeError(
                f"GCP OIDC metadata returned HTTP {config_response.status_code}, expected 200"
            )
        config_bytes = read_bounded_body(
            config_response, MAX_OIDC_CONFIG_BYTES, "GCP OIDC metadata"
        )
    try:
        config = json.loads(config_bytes)
    except (json.JSONDecodeError, UnicodeDecodeError) as exc:
        raise ValueError(f"GCP OIDC metadata is not valid JSON: {exc}") from exc
    if not isinstance(config, dict):
        raise ValueError("GCP OIDC metadata must be a JSON object")
    if config.get("issuer") != GCP_ISSUER:
        raise ValueError(
            f"GCP OIDC metadata issuer {config.get('issuer')!r} does not match {GCP_ISSUER!r}"
        )
    jwks_uri = validate_jwks_uri(config.get("jwks_uri"))

    with requests.get(
        jwks_uri,
        timeout=timeout,
        verify=True,
        allow_redirects=False,
        stream=True,
    ) as jwks_response:
        if jwks_response.status_code != 200:
            raise RuntimeError(
                f"GCP JWKS returned HTTP {jwks_response.status_code}, expected 200"
            )
        jwks_bytes = read_bounded_body(jwks_response, MAX_JWKS_BYTES, "GCP JWKS")
        jwks_content_type = response_content_type(jwks_response)
    return jwks_bytes, jwks_content_type, jwks_uri


# --------------------------------------------------------------------------
# Bridge entry point
# --------------------------------------------------------------------------


async def verify_trustedrouter(request: dict[str, Any]) -> None:
    """Verify a TrustedRouter GCP Confidential Space gateway origin."""
    verifier_id = verifier_id_for(PROVIDER)

    def reject(reason: str, **extra: Any) -> None:
        failed(PROVIDER, reason, verifier_id=verifier_id, **extra)

    try:
        options = provider_options(request)
        subjects = accepted_subjects(options)
    except ValueError as exc:
        reject(str(exc), failure="verifier_misconfigured")
        return
    if not subjects:
        reject(
            "trustedrouter upstream has no accepted_subjects; refusing an unpinned "
            "Confidential Space image",
            failure="verifier_misconfigured",
        )
        return

    try:
        endpoint = parse_origin(request.get("url_origin"))
        timeout = request_timeout_seconds(request, 60)
    except ValueError as exc:
        reject(str(exc), failure="verifier_misconfigured")
        return

    nonce = secrets.token_hex(32)
    attestation_url = f"{endpoint.origin}{ATTESTATION_PATH}"

    try:
        att_body, att_content_type, peer_cert_der = await asyncio.to_thread(
            fetch_attestation, endpoint.host, endpoint.port, nonce, timeout
        )
    except (ResponseTooLarge, ValueError) as exc:
        reject(str(exc), failure="evidence_invalid")
        return
    except Exception as exc:  # noqa: BLE001
        reject(
            f"failed to fetch trustedrouter attestation: {exc}",
            failure="evidence_unavailable",
        )
        return

    try:
        jwks_bytes, jwks_content_type, jwks_url = await asyncio.to_thread(
            fetch_gcp_jwks, timeout
        )
    except (ResponseTooLarge, ValueError) as exc:
        reject(str(exc), failure="evidence_invalid")
        return
    except Exception as exc:  # noqa: BLE001
        reject(
            f"failed to fetch Google Confidential Space JWKS: {exc}",
            failure="evidence_unavailable",
        )
        return

    # Evidence preserves the exact raw JWT, peer leaf certificate DER, and
    # Google JWKS bytes consumed by verification so auditors can recheck offline.
    evidence = raw_http_bundle_evidence(
        [
            raw_http_item("attestation", attestation_url, att_content_type, att_body),
            raw_http_item("tls-leaf-cert", endpoint.origin, "application/pkix-cert", peer_cert_der),
            raw_http_item("jwks", jwks_url, jwks_content_type, jwks_bytes),
        ],
        source_url=attestation_url,
    )

    try:
        jwks = json.loads(jwks_bytes)
    except (json.JSONDecodeError, UnicodeDecodeError) as exc:
        reject(
            f"Google Confidential Space JWKS is not valid JSON: {exc}",
            failure="evidence_invalid",
            evidence=evidence,
        )
        return
    if not isinstance(jwks, dict):
        reject(
            "Google Confidential Space JWKS must be a JSON object",
            failure="evidence_invalid",
            evidence=evidence,
        )
        return

    try:
        header, claims, signing_input, signature = parse_jwt(att_body)
    except ValueError as exc:
        reject(str(exc), failure="evidence_invalid", evidence=evidence)
        return

    # 1. Verify RS256 signature against Google Confidential Space JWKS.
    try:
        kid = verify_rs256_signature(jwks, header, signing_input, signature)
    except ValueError as exc:
        reject(str(exc), failure="quote_invalid", evidence=evidence)
        return

    # 2. Verify token lifetime (exp / optional nbf).
    now = current_time()
    exp = claims.get("exp")
    if type(exp) is not int:
        reject(
            "trustedrouter attestation JWT is missing an integer exp claim",
            failure="evidence_invalid",
            evidence=evidence,
        )
        return
    if exp <= now:
        reject(
            f"trustedrouter attestation JWT expired at {exp} (now={now})",
            failure="evidence_invalid",
            evidence=evidence,
        )
        return
    nbf = claims.get("nbf")
    if nbf is not None:
        if type(nbf) is not int:
            reject(
                "trustedrouter attestation JWT nbf claim must be an integer",
                failure="evidence_invalid",
                evidence=evidence,
            )
            return
        if nbf > now + CLOCK_SKEW_SECONDS:
            reject(
                f"trustedrouter attestation JWT is not valid until {nbf} (now={now})",
                failure="evidence_invalid",
                evidence=evidence,
            )
            return

    # 3. Verify issuer, audience, and Confidential Space security posture.
    issuer = claims.get("iss")
    if issuer != GCP_ISSUER:
        reject(
            f"unexpected trustedrouter JWT issuer {issuer!r}; expected {GCP_ISSUER!r}",
            failure="quote_invalid",
            evidence=evidence,
        )
        return
    try:
        audiences = _string_list_claim(claims, "aud")
    except ValueError as exc:
        reject(str(exc), failure="evidence_invalid", evidence=evidence)
        return
    if DEFAULT_AUDIENCE not in audiences:
        reject(
            f"trustedrouter JWT aud {audiences!r} does not contain {DEFAULT_AUDIENCE!r}",
            failure="policy_rejected",
            evidence=evidence,
        )
        return
    if claims.get("swname") != EXPECTED_SWNAME:
        reject(
            f"trustedrouter workload swname {claims.get('swname')!r} is not {EXPECTED_SWNAME!r}",
            failure="policy_rejected",
            evidence=evidence,
        )
        return
    if claims.get("secboot") is not True:
        reject(
            "trustedrouter Confidential Space workload does not report secboot=true",
            failure="policy_rejected",
            evidence=evidence,
        )
        return
    if claims.get("dbgstat") != EXPECTED_DBGSTAT:
        reject(
            f"trustedrouter Confidential Space workload reports dbgstat="
            f"{claims.get('dbgstat')!r}, expected {EXPECTED_DBGSTAT!r}",
            failure="policy_rejected",
            evidence=evidence,
        )
        return
    hwmodel = claims.get("hwmodel")
    if not isinstance(hwmodel, str) or hwmodel not in SUPPORTED_HWMODELS:
        reject(
            f"unsupported trustedrouter confidential hardware model {hwmodel!r}",
            failure="policy_rejected",
            evidence=evidence,
        )
        return

    # 4. Platform TCB freshness when surfaced in the TDX block.
    tcb_status: str | None = None
    tcb_date: str | None = None
    tcb_eval_num: int | None = None
    tdx_claims = claims.get("tdx")
    if isinstance(tdx_claims, dict):
        raw_tcb = tdx_claims.get("gcp_attester_tcb_status")
        if isinstance(raw_tcb, str) and raw_tcb.strip():
            tcb_status = raw_tcb.strip()
            if tcb_status.lower() in REJECTED_TCB_STATUSES:
                reject(
                    f"trustedrouter platform TCB status is {tcb_status}",
                    failure="policy_rejected",
                    evidence=evidence,
                )
                return
        raw_date = tdx_claims.get("gcp_attester_tcb_date")
        if isinstance(raw_date, str) and raw_date.strip():
            tcb_date = raw_date.strip()
        raw_eval = tdx_claims.get("tcb_evaluation_data_number")
        if type(raw_eval) is int:
            tcb_eval_num = raw_eval

    # 5. Pin measured container image digest against operator accepted_subjects.
    submods = claims.get("submods")
    container = submods.get("container") if isinstance(submods, dict) else None
    if not isinstance(container, dict):
        reject(
            "trustedrouter attestation JWT is missing submods.container",
            failure="evidence_invalid",
            evidence=evidence,
        )
        return
    image_digest = container.get("image_digest")
    if not isinstance(image_digest, str) or not _IMAGE_DIGEST_RE.fullmatch(image_digest):
        reject(
            f"trustedrouter container image_digest {image_digest!r} must be "
            "sha256:<64 lowercase hex>",
            failure="evidence_invalid",
            evidence=evidence,
        )
        return
    image_reference = container.get("image_reference")
    image_reference_str = image_reference if isinstance(image_reference, str) else ""
    subject = f"{SUBJECT_PREFIX}{image_digest}"
    if subject not in subjects:
        reject(
            f"trustedrouter image subject {subject} is not in accepted_subjects",
            failure="provenance_not_accepted",
            evidence=evidence,
            observed_subject=subject,
            observed_image_digest=image_digest,
            observed_image_reference=image_reference_str,
        )
        return

    # 6. Verify fresh challenge nonce and same-connection TLS leaf binding.
    try:
        eat_nonces = [entry.lower() for entry in _string_list_claim(claims, "eat_nonce")]
    except ValueError as exc:
        reject(str(exc), failure="evidence_invalid", evidence=evidence)
        return
    if not _safe_contains(eat_nonces, nonce):
        reject(
            "trustedrouter JWT eat_nonce does not contain the request challenge nonce",
            failure="binding_mismatch",
            evidence=evidence,
        )
        return

    try:
        cert_sha256, spki_sha256 = cert_hashes(peer_cert_der)
    except Exception as exc:  # noqa: BLE001
        reject(
            f"failed to parse trustedrouter peer TLS leaf certificate: {exc}",
            failure="evidence_invalid",
            evidence=evidence,
        )
        return
    if not _safe_contains(eat_nonces, cert_sha256):
        reject(
            "trustedrouter JWT eat_nonce does not bind the live TLS leaf certificate",
            failure="binding_mismatch",
            evidence=evidence,
        )
        return

    provider_claims: dict[str, Any] = {
        "trust_boundary": "trustedrouter-gcp-confidential-space-gateway",
        "evidence_scope": "router",
        "attestation_issuer": GCP_ISSUER,
        "attestation_audience": DEFAULT_AUDIENCE,
        "hwmodel": hwmodel,
        "swname": EXPECTED_SWNAME,
        "secboot": True,
        "dbgstat": EXPECTED_DBGSTAT,
        "accepted_subject": subject,
        "image_digest": image_digest,
        "tls_cert_sha256": cert_sha256,
        "tls_spki_sha256": spki_sha256,
        "eat_nonce_matched": True,
        "tls_cert_bound_in_eat_nonce": True,
        "jwt_kid": kid,
        "jwt_exp": exp,
    }
    if image_reference_str:
        provider_claims["image_reference"] = image_reference_str
    # The image digest does not cover launch-time overrides, so record them.
    env_override = container.get("env_override")
    if isinstance(env_override, dict) and all(
        isinstance(key, str) and isinstance(value, str) for key, value in env_override.items()
    ):
        provider_claims["env_override"] = dict(sorted(env_override.items()))
    swversion = claims.get("swversion")
    if isinstance(swversion, list) and all(isinstance(item, str) for item in swversion):
        provider_claims["swversion"] = swversion
    cs_submod = submods.get("confidential_space") if isinstance(submods, dict) else None
    if isinstance(cs_submod, dict):
        support_attrs = cs_submod.get("support_attributes")
        if isinstance(support_attrs, list) and all(
            isinstance(item, str) for item in support_attrs
        ):
            provider_claims["support_attributes"] = support_attrs
    sub = claims.get("sub")
    if isinstance(sub, str) and sub:
        provider_claims["gce_instance_sub"] = sub
    if tcb_status is not None:
        provider_claims["tcb_status"] = tcb_status
    if tcb_date is not None:
        provider_claims["tcb_date"] = tcb_date
    if tcb_eval_num is not None:
        provider_claims["tcb_evaluation_data_number"] = tcb_eval_num

    emit(
        {
            "result": "verified",
            "verifier_id": verifier_id,
            "attested_scope": "router",
            "evidence": evidence,
            "channel_bindings": [
                {
                    "type": "tls_spki_sha256",
                    "origin": endpoint.origin,
                    "spki_sha256": spki_sha256,
                }
            ],
            "provider_claims": provider_claims,
        }
    )
