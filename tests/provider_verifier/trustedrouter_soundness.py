#!/usr/bin/env python3
"""Hermetic soundness checks for the trustedrouter provider verifier bridge.

The network fetches and wall clock are replaced by deterministic fixtures that
mint real RS256-signed JWTs and real X.509 leaf certificates reacting to the
bridge's freshly generated nonce. Everything the gateway owns stays real:
RS256 signature verification against JWKS, lifetime checks, issuer/audience and
Confidential Space posture checks (swname, secboot, dbgstat, hwmodel, revoked
TCB), container image digest pinning, fresh nonce + live TLS leaf cert binding,
SPKI derivation from the attested leaf cert, exact-bytes multipart evidence,
and router scope.

Run: uv run python tests/provider_verifier/trustedrouter_soundness.py
"""

from __future__ import annotations

import asyncio
import base64
import datetime
import hashlib
import io
import json
import sys
from contextlib import redirect_stdout
from pathlib import Path
from typing import Any

from cryptography import x509
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec, padding, rsa
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from cryptography.x509.oid import NameOID

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))

import provider_verifier.trustedrouter as tr  # noqa: E402
from provider_verifier.common import ResponseTooLarge  # noqa: E402

ORIGIN = "https://api.confidential.trustedrouter.com"
JWKS_URL = (
    "https://www.googleapis.com/service_accounts/v1/metadata/jwk/"
    "signer@confidentialspace-sign.iam.gserviceaccount.com"
)
MODEL = "trustedrouter/e2e"
NOW = 1_796_075_000
IMAGE_DIGEST = "sha256:" + "2b" * 32
IMAGE_DIGEST_ALT = "sha256:" + "4d" * 32
IMAGE_REF = "us-central1-docker.pkg.dev/quill-cloud-proxy/quill/enclave-multi:gcp-release-test"
SUBJECT = f"{tr.SUBJECT_PREFIX}{IMAGE_DIGEST}"
SUBJECT_ALT = f"{tr.SUBJECT_PREFIX}{IMAGE_DIGEST_ALT}"
KID = "test-gcp-cs-kid-1"


def _b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def _int_b64url(value: int) -> str:
    length = (value.bit_length() + 7) // 8 or 1
    return _b64url(value.to_bytes(length, "big"))


def _make_rsa_keypair(key_size: int = 2048) -> tuple[rsa.RSAPrivateKey, dict[str, Any]]:
    priv = rsa.generate_private_key(public_exponent=65537, key_size=key_size)
    pub_nums = priv.public_key().public_numbers()
    jwk = {
        "kty": "RSA",
        "kid": KID,
        "use": "sig",
        "alg": "RS256",
        "n": _int_b64url(pub_nums.n),
        "e": _int_b64url(pub_nums.e),
    }
    return priv, jwk


def _make_leaf_cert(common_name: str = "api.confidential.trustedrouter.com") -> tuple[bytes, str, str]:
    key = ec.generate_private_key(ec.SECP256R1())
    subject = issuer = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, common_name)])
    not_before = datetime.datetime(2026, 11, 1, tzinfo=datetime.timezone.utc)
    not_after = datetime.datetime(2027, 2, 1, tzinfo=datetime.timezone.utc)
    cert = (
        x509.CertificateBuilder()
        .subject_name(subject)
        .issuer_name(issuer)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(not_before)
        .not_valid_after(not_after)
        .sign(key, hashes.SHA256())
    )
    der = cert.public_bytes(Encoding.DER)
    spki = cert.public_key().public_bytes(Encoding.DER, PublicFormat.SubjectPublicKeyInfo)
    return der, hashlib.sha256(der).hexdigest(), hashlib.sha256(spki).hexdigest()


SIGNING_KEY, SIGNING_JWK = _make_rsa_keypair(2048)
OTHER_KEY, _ = _make_rsa_keypair(2048)
SMALL_KEY, SMALL_JWK = _make_rsa_keypair(1024)
LEAF_DER, LEAF_SHA256, LEAF_SPKI = _make_leaf_cert()
OTHER_LEAF_DER, OTHER_LEAF_SHA256, _ = _make_leaf_cert("other.trustedrouter.com")


def _sign_jwt(
    header: dict[str, Any],
    payload: dict[str, Any],
    signing_key: rsa.RSAPrivateKey = SIGNING_KEY,
    tamper_signature: bool = False,
) -> bytes:
    header_b64 = _b64url(json.dumps(header, separators=(",", ":")).encode("utf-8"))
    payload_b64 = _b64url(json.dumps(payload, separators=(",", ":")).encode("utf-8"))
    signing_input = f"{header_b64}.{payload_b64}".encode("ascii")
    sig = signing_key.sign(signing_input, padding.PKCS1v15(), hashes.SHA256())
    if tamper_signature:
        sig = bytes([sig[0] ^ 0xFF]) + sig[1:]
    return f"{header_b64}.{payload_b64}.{_b64url(sig)}".encode("ascii")


class Fixture:
    """TrustedRouter gateway + Google Confidential Space JWKS stand-in."""

    def __init__(self, **overrides: Any) -> None:
        self.o = overrides
        self.nonce: str | None = None
        self.att_body: bytes = b""
        self.peer_cert_der: bytes = self.o.get("peer_cert_der", LEAF_DER)
        self.jwks_body: bytes = b""

    def fetch_attestation(
        self, host: str, port: int, nonce: str, timeout: int
    ) -> tuple[bytes, str, bytes]:
        self.nonce = nonce
        if "att_error" in self.o:
            raise self.o["att_error"]

        header = {"alg": "RS256", "kid": KID, "typ": "JWT"}
        header.update(self.o.get("header", {}))

        bound_cert = self.o.get("bound_cert_sha256", LEAF_SHA256)
        bound_nonce = self.o.get("bound_nonce", nonce)
        eat_nonce = self.o.get("eat_nonce", [bound_cert, "aa" * 32, bound_nonce])

        payload: dict[str, Any] = {
            "iss": tr.GCP_ISSUER,
            "aud": tr.DEFAULT_AUDIENCE,
            "iat": NOW - 60,
            "nbf": NOW - 60,
            "exp": NOW + 3600,
            "sub": "https://www.googleapis.com/compute/v1/projects/quill-cloud-proxy/zones/us-central1-b/instances/test-1",
            "swname": tr.EXPECTED_SWNAME,
            "swversion": ["261100"],
            "secboot": True,
            "dbgstat": tr.EXPECTED_DBGSTAT,
            "hwmodel": "GCP_INTEL_TDX",
            "eat_nonce": eat_nonce,
            "submods": {
                "confidential_space": {
                    "support_attributes": ["LATEST", "STABLE", "USABLE"],
                },
                "container": {
                    "image_digest": IMAGE_DIGEST,
                    "image_reference": IMAGE_REF,
                    "env_override": {"QUILL_GCP_REGION": "us-central1", "QUILL_API_HOST": "api.confidential.trustedrouter.com"},
                },
            },
            "tdx": {
                "gcp_attester_tcb_status": "UpToDate",
                "gcp_attester_tcb_date": "2025-05-14T00:00:00Z",
                "tcb_evaluation_data_number": 19,
            },
        }
        if self.o.get("omit_tdx"):
            payload.pop("tdx", None)
        if "tcb_status" in self.o:
            payload["tdx"]["gcp_attester_tcb_status"] = self.o["tcb_status"]
        if "image_digest" in self.o:
            payload["submods"]["container"]["image_digest"] = self.o["image_digest"]
        if "claims" in self.o:
            payload.update(self.o["claims"])
        for key in self.o.get("drop_claims", ()):
            payload.pop(key, None)

        if "raw_att_body" in self.o:
            self.att_body = self.o["raw_att_body"]
        else:
            self.att_body = _sign_jwt(
                header,
                payload,
                signing_key=self.o.get("signing_key", SIGNING_KEY),
                tamper_signature=bool(self.o.get("tamper_signature", False)),
            )
        return self.att_body, self.o.get("att_ct", "application/cbor"), self.peer_cert_der

    def fetch_gcp_jwks(self, timeout: int) -> tuple[bytes, str, str]:
        if "jwks_error" in self.o:
            raise self.o["jwks_error"]
        if "raw_jwks_body" in self.o:
            self.jwks_body = self.o["raw_jwks_body"]
        else:
            jwks = self.o.get("jwks", {"keys": [SIGNING_JWK]})
            self.jwks_body = json.dumps(jwks, indent=1).encode("utf-8")
        return self.jwks_body, "application/json", JWKS_URL


def _run(
    subjects: tuple[str, ...] = (SUBJECT,),
    origin: str = ORIGIN,
    extra_options: dict[str, str] | None = None,
    **overrides: Any,
) -> tuple[dict[str, Any], Fixture]:
    fixture = Fixture(**overrides)
    tr.fetch_attestation = fixture.fetch_attestation
    tr.fetch_gcp_jwks = fixture.fetch_gcp_jwks
    tr.current_time = lambda: NOW
    options = {f"{tr.ACCEPTED_SUBJECT_OPTION}{s}": "true" for s in subjects}
    options.update(extra_options or {})
    request = {
        "provider": "trustedrouter",
        "url_origin": origin,
        "model_id": MODEL,
        "timeout_seconds": 5,
        "provider_options": options,
    }
    buf = io.StringIO()
    with redirect_stdout(buf):
        asyncio.run(tr.verify_trustedrouter(request))
    return json.loads(buf.getvalue()), fixture


def check() -> list[str]:
    failures: list[str] = []

    def expect(name: str, cond: bool, detail: Any = "") -> None:
        if not cond:
            failures.append(f"{name}: {detail}")

    def rejects(name: str, needle: str, expected_failure: str | None = None, **kwargs: Any) -> dict[str, Any]:
        out, _ = _run(**kwargs)
        expect(name, out.get("result") == "failed", out)
        expect(f"{name} reason", needle in str(out.get("reason")), out.get("reason"))
        if expected_failure is not None:
            expect(f"{name} failure", out.get("failure") == expected_failure, out)
        expect(f"{name} no binding", not out.get("channel_bindings"), out)
        return out

    # ---- pure helpers ------------------------------------------------------
    expect(
        "allowed jwks uri",
        tr.validate_jwks_uri(JWKS_URL) == JWKS_URL,
    )
    for bad_uri in [
        "http://www.googleapis.com/jwks",
        "https://evil.example/jwks",
        "https://user@www.googleapis.com/jwks",
        "https://www.googleapis.com:8443/jwks",
        "https://www.googleapis.com/jwks?x=1",
    ]:
        try:
            tr.validate_jwks_uri(bad_uri)
            failures.append(f"validate_jwks_uri accepted {bad_uri!r}")
        except ValueError:
            pass

    # ---- positive paths ----------------------------------------------------
    out, fixture = _run()
    expect("verified", out.get("result") == "verified", out)
    expect("scope is router", out.get("attested_scope") == "router", out)
    expect("verifier id", out.get("verifier_id") == "private-ai-verifier/trustedrouter/v1", out)
    expect(
        "binding",
        out.get("channel_bindings")
        == [{"type": "tls_spki_sha256", "origin": ORIGIN, "spki_sha256": LEAF_SPKI}],
        out.get("channel_bindings"),
    )
    claims = out.get("provider_claims") or {}
    expect("trust boundary", claims.get("trust_boundary") == "trustedrouter-gcp-confidential-space-gateway", claims)
    expect("accepted subject", claims.get("accepted_subject") == SUBJECT, claims)
    expect("image digest", claims.get("image_digest") == IMAGE_DIGEST, claims)
    expect("tls cert sha256", claims.get("tls_cert_sha256") == LEAF_SHA256, claims)
    expect("tls spki sha256", claims.get("tls_spki_sha256") == LEAF_SPKI, claims)
    expect("tcb status", claims.get("tcb_status") == "UpToDate", claims)
    expect("hwmodel", claims.get("hwmodel") == "GCP_INTEL_TDX", claims)
    expect(
        "env_override recorded",
        claims.get("env_override")
        == {"QUILL_API_HOST": "api.confidential.trustedrouter.com", "QUILL_GCP_REGION": "us-central1"},
        claims,
    )

    evidence = out.get("evidence") or {}
    data = str(evidence.get("data", ""))
    decoded = base64.b64decode(data.split(",", 1)[1]) if "," in data else b""
    expect("evidence multipart", data.startswith("data:multipart/mixed;boundary="), data[:60])
    expect("evidence digest", evidence.get("digest") == "sha256:" + hashlib.sha256(decoded).hexdigest(), evidence)
    expect("evidence preserves exact jwt", fixture.att_body in decoded)
    expect("evidence preserves exact leaf cert", LEAF_DER in decoded)
    expect("evidence preserves exact jwks", fixture.jwks_body in decoded)

    # Rolling deploy: second pin matches; aud as list also accepted.
    out, _ = _run(
        subjects=(SUBJECT_ALT, SUBJECT),
        claims={"aud": ["other", tr.DEFAULT_AUDIENCE]},
    )
    expect("rolling pin + list aud", out.get("result") == "verified", out)

    # AMD SEV-SNP without TDX block verifies cleanly and omits tcb_status.
    out, _ = _run(omit_tdx=True, claims={"hwmodel": "GCP_AMD_SEV_SNP"})
    expect("sev-snp verified", out.get("result") == "verified", out)
    expect("sev-snp omits tcb_status", "tcb_status" not in (out.get("provider_claims") or {}), out)

    # The trusted-only origin verifies too.
    out, _ = _run(origin="https://api.trusted.trustedrouter.com")
    expect("trusted origin verified", out.get("result") == "verified", out)

    # OutOfDate TCB is verified and surfaced for tri-state refutation in Rust.
    out, _ = _run(tcb_status="OutOfDate")
    expect("out-of-date passes bridge", out.get("result") == "verified", out)
    expect("out-of-date recorded", (out.get("provider_claims") or {}).get("tcb_status") == "OutOfDate", out)

    # ---- configuration failures -------------------------------------------
    rejects("no pin", "no accepted_subjects", "verifier_misconfigured", subjects=())
    rejects("malformed pin", "must be gcp-cs-image:sha256:", "verifier_misconfigured", subjects=("sha256:" + "ab" * 32,))
    rejects("plain http", "must be https", "verifier_misconfigured", origin="http://api.confidential.trustedrouter.com")
    rejects("origin with path", "must not include a path", "verifier_misconfigured", origin="https://api.confidential.trustedrouter.com/v1")
    rejects("origin with userinfo", "must not contain userinfo", "verifier_misconfigured", origin="https://u@api.confidential.trustedrouter.com")
    for bad_origin in [
        "https://api.trustedrouter.com",
        "https://api.confidential.trustedrouter.com:8443",
        "https://api.confidential.trustedrouter.com.example.com",
    ]:
        rejects(f"origin {bad_origin}", "must be one of", "verifier_misconfigured", origin=bad_origin)

    # ---- fetch & wire failures --------------------------------------------
    rejects("unreachable attestation", "failed to fetch trustedrouter attestation", "evidence_unavailable", att_error=OSError("down"))
    rejects("oversized attestation", "exceeds", "evidence_invalid", att_error=ResponseTooLarge("attestation exceeds 131072 bytes"))
    rejects("unreachable jwks", "failed to fetch Google Confidential Space JWKS", "evidence_unavailable", jwks_error=OSError("down"))
    rejects("invalid jwks json", "not valid JSON", "evidence_invalid", raw_jwks_body=b"not-json")
    rejects("malformed jwt", "3 JWT segments", "evidence_invalid", raw_att_body=b"not.a.valid.jwt")

    # ---- signature & header failures --------------------------------------
    rejects("tampered signature", "signature verification failed", "quote_invalid", tamper_signature=True)
    rejects("wrong signing key", "signature verification failed", "quote_invalid", signing_key=OTHER_KEY)
    rejects("unknown kid", "no JWK with kid=", "quote_invalid", header={"kid": "missing-kid"})
    rejects("alg none", "unsupported JWT alg", "quote_invalid", header={"alg": "none"})
    rejects("alg HS256", "unsupported JWT alg", "quote_invalid", header={"alg": "HS256"})
    rejects("crit header", "critical header", "quote_invalid", header={"crit": ["exp"]})
    rejects("weak rsa key", "below 2048 bits", "quote_invalid", signing_key=SMALL_KEY, jwks={"keys": [SMALL_JWK]})

    # ---- lifetime failures ------------------------------------------------
    rejects("expired jwt", "expired", "evidence_invalid", claims={"exp": NOW - 1})
    rejects("exp equals now", "expired", "evidence_invalid", claims={"exp": NOW})
    rejects("bool exp", "integer exp", "evidence_invalid", claims={"exp": True})
    rejects("future nbf", "not valid until", "evidence_invalid", claims={"nbf": NOW + tr.CLOCK_SKEW_SECONDS + 1})

    # ---- Confidential Space policy failures -------------------------------
    rejects("wrong issuer", "unexpected trustedrouter JWT issuer", "quote_invalid", claims={"iss": "https://evil.example"})
    rejects("wrong audience", "does not contain", "policy_rejected", claims={"aud": "other-app"})
    rejects("wrong swname", "swname", "policy_rejected", claims={"swname": "OTHER_OS"})
    rejects("secboot false", "secboot=true", "policy_rejected", claims={"secboot": False})
    rejects("debug enabled", "dbgstat=", "policy_rejected", claims={"dbgstat": "enabled"})
    rejects("unsupported hwmodel", "hardware model", "policy_rejected", claims={"hwmodel": "NONE"})
    for weak in ("GCP_AMD_SEV", "GCP_AMD_SEV_ES"):
        rejects(f"{weak} lacks memory integrity", "hardware model", "policy_rejected", omit_tdx=True, claims={"hwmodel": weak})
    rejects("revoked tcb", "Revoked", "policy_rejected", tcb_status="Revoked")

    # ---- workload pin failures --------------------------------------------
    unpinned = rejects(
        "unpinned image digest",
        "not in accepted_subjects",
        "provenance_not_accepted",
        image_digest=IMAGE_DIGEST_ALT,
    )
    expect("reports observed subject", unpinned.get("observed_subject") == SUBJECT_ALT, unpinned)
    expect("reports observed image digest", unpinned.get("observed_image_digest") == IMAGE_DIGEST_ALT, unpinned)
    rejects("malformed image digest", "must be sha256:", "evidence_invalid", image_digest="sha256:nothex")

    # ---- freshness & TLS leaf binding failures ----------------------------
    rejects("replayed challenge nonce", "challenge nonce", "binding_mismatch", bound_nonce="00" * 32)
    rejects("missing eat_nonce", "eat_nonce", "evidence_invalid", drop_claims=("eat_nonce",))
    rejects("swapped peer tls cert", "live TLS leaf certificate", "binding_mismatch", peer_cert_der=OTHER_LEAF_DER)
    rejects("wrong bound cert in jwt", "live TLS leaf certificate", "binding_mismatch", bound_cert_sha256=OTHER_LEAF_SHA256)

    return failures


if __name__ == "__main__":
    problems = check()
    if problems:
        for line in problems:
            print(f"FAIL: {line}", file=sys.stderr)
        sys.exit(1)
    print("trustedrouter bridge soundness: ok")
