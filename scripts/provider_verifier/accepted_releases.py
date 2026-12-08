"""Fetch and verify a signed list of accepted releases.

The list says, per workload, which models it serves, whether the gateway may
refuse a node of those models that runs anything else (`enforce`), and, for
every accepted release, the dstack apps it covers, each named by its KMS and
app ID, with the compose hash it renders for that app. A GitHub
Actions workflow signs it; the gateway's static config names the list's URL and
that workflow's identity. Nothing here trusts the server the list came from:
the bytes count only if a Sigstore bundle, valid under Sigstore's public-good
trust root, says that identity signed them on a GitHub-hosted runner.

The trust root is refreshed from Sigstore when it can be reached, so a key
rotation there does not strand a gateway on an old list, and falls back to the
copy already on disk (the one shipped with the `sigstore` package, or a newer
one an earlier refresh fetched) when it cannot.
"""

from __future__ import annotations

import hashlib
import json
import re
from typing import Any, Callable
from urllib.parse import urlparse

SCHEMA = "accepted-releases/v1"
GITHUB_ACTIONS_ISSUER = "https://token.actions.githubusercontent.com"
MAX_LIST_BYTES = 4 * 1024 * 1024
MAX_BUNDLE_BYTES = 4 * 1024 * 1024
MAX_ATTESTATIONS = 8
_IDENTITY = re.compile(
    r"https://github\.com/(?P<owner>[A-Za-z0-9_.-]+)/(?P<repo>[A-Za-z0-9_.-]+)"
    r"/\.github/workflows/[A-Za-z0-9_.-]+\.ya?ml@refs/heads/[A-Za-z0-9_./-]+"
)
_HASH = re.compile(r"[0-9a-f]{64}")
_APP_ID = re.compile(r"[0-9a-f]{40}")
_APP_KEYS = {"kms", "app_id", "compose_hash"}


class AcceptedReleasesError(Exception):
    """The list could not be fetched, is not signed as required, or is malformed."""


def bundle_url(signer_identity: str, sha256: str) -> str:
    """Where GitHub serves the attestations of an artifact of the signer's repository."""
    match = _IDENTITY.fullmatch(signer_identity)
    if not match or ".." in signer_identity or match["owner"] == "." or match["repo"] == ".":
        raise AcceptedReleasesError(
            "signer_identity must be a GitHub Actions workflow on a branch: "
            "https://github.com/<owner>/<repo>/.github/workflows/<file>@refs/heads/<branch>"
        )
    return f"https://api.github.com/repos/{match['owner']}/{match['repo']}/attestations/sha256:{sha256}"


def fetch(url: str, timeout: int, limit: int) -> bytes:
    """GET an https URL, refusing a redirect to another scheme and a body over `limit`."""
    import requests

    if urlparse(url).scheme != "https":
        raise AcceptedReleasesError(f"{url} is not an https URL")
    with requests.get(url, timeout=timeout, stream=True, headers={"Accept": "application/json"}) as response:
        if any(urlparse(hop.url).scheme != "https" for hop in (*response.history, response)):
            raise AcceptedReleasesError(f"{url} redirected off https")
        if response.status_code != 200:
            raise AcceptedReleasesError(f"{url} answered HTTP {response.status_code}")
        body = response.raw.read(limit + 1, decode_content=True)
    if len(body) > limit:
        raise AcceptedReleasesError(f"{url} is larger than {limit} bytes")
    return body


def trust_root_verifier() -> Any:
    """A verifier under Sigstore's current trust root, or the copy on disk when Sigstore cannot be reached."""
    from sigstore.verify import Verifier

    try:
        return Verifier.production(offline=False)
    except Exception:  # noqa: BLE001 - any failure to refresh falls back to the packaged root
        return Verifier.production(offline=True)


def verify_signature(
    data: bytes, bundle: dict[str, Any], signer_identity: str, verifier: Any | None = None
) -> None:
    """Raise unless `bundle` shows that `signer_identity` signed exactly `data` on a GitHub-hosted runner."""
    from sigstore.errors import Error as SigstoreError
    from sigstore.models import Bundle
    from sigstore.verify import policy

    wanted = policy.AllOf(
        [
            policy.Identity(identity=signer_identity, issuer=GITHUB_ACTIONS_ISSUER),
            policy.OIDCRunnerEnvironment("github-hosted"),
        ]
    )
    try:
        payload_type, payload = (verifier or trust_root_verifier()).verify_dsse(
            Bundle.from_json(json.dumps(bundle)), wanted
        )
        statement = json.loads(payload)
        if not isinstance(statement, dict) or not isinstance(statement.get("subject"), list):
            raise AcceptedReleasesError(f"signature not valid for {signer_identity}: malformed in-toto statement")
        subjects = {
            digest.get("sha256")
            for subject in statement["subject"]
            if isinstance(subject, dict) and isinstance(digest := subject.get("digest"), dict)
        }
    except (SigstoreError, ValueError, KeyError, TypeError, AttributeError) as error:
        raise AcceptedReleasesError(f"signature not valid for {signer_identity}: {error}") from None
    if payload_type != "application/vnd.in-toto+json" or hashlib.sha256(data).hexdigest() not in subjects:
        raise AcceptedReleasesError("the signed statement is not about these bytes")


def _verifier_with_one_trust_root() -> Callable[[bytes, dict[str, Any], str], None]:
    verifier = trust_root_verifier()
    return lambda data, bundle, identity: verify_signature(data, bundle, identity, verifier=verifier)


def parse(data: bytes) -> dict[str, Any]:
    """The list as {sequence, workloads}, after checking every field the gateway relies on."""
    try:
        document = json.loads(data)
    except ValueError as error:
        raise AcceptedReleasesError(f"the list is not JSON: {error}") from None
    if not isinstance(document, dict) or document.get("schema") != SCHEMA:
        raise AcceptedReleasesError(f"the list's schema is not {SCHEMA!r}")
    sequence, workloads = document.get("sequence"), document.get("workloads")
    if type(sequence) is not int or sequence < 1 or not isinstance(workloads, dict):
        raise AcceptedReleasesError("the list needs a whole `sequence` of at least 1 and a `workloads` object")
    out: dict[str, Any] = {}
    for name, entry in workloads.items():
        problem = f"workload {name!r}"
        if not isinstance(entry, dict) or type(entry.get("enforce")) is not bool:
            raise AcceptedReleasesError(f"{problem} needs a boolean `enforce`")
        models, releases = entry.get("models"), entry.get("releases")
        if not isinstance(models, list) or not all(isinstance(model, str) and model for model in models):
            raise AcceptedReleasesError(f"{problem} needs `models`, a list of model ids")
        if not isinstance(releases, list):
            raise AcceptedReleasesError(f"{problem} needs `releases`, a list")
        kept = []
        for release in releases:
            apps = release.get("apps") if isinstance(release, dict) else None
            if not isinstance(apps, list) or not isinstance(release.get("release"), str) or set(release) != {"release", "apps"}:
                raise AcceptedReleasesError(f"{problem} has a release without a tag or without `apps`")
            for app in apps:
                if (
                    not isinstance(app, dict)
                    or set(app) != _APP_KEYS
                    or not isinstance(app["kms"], str)
                    or not app["kms"]
                    or not isinstance(app["app_id"], str)
                    or not _APP_ID.fullmatch(app["app_id"])
                    or not isinstance(app["compose_hash"], str)
                    or not _HASH.fullmatch(app["compose_hash"])
                ):
                    raise AcceptedReleasesError(
                        f"{problem} has an app that is not {{kms, app_id (40 hex), compose_hash (64 hex)}}"
                    )
            kept.append({"release": release["release"], "compose_hashes": sorted({app["compose_hash"] for app in apps})})
        out[name] = {"models": models, "enforce": entry["enforce"], "releases": kept}
    return {"sequence": sequence, "workloads": out}


def load(
    url: str,
    signer_identity: str,
    timeout: int = 30,
    known_sha256: str | None = None,
    get: Callable[[str, int, int], bytes] = fetch,
    verify: Callable[[bytes, dict[str, Any], str], None] | None = None,
) -> dict[str, Any]:
    """Fetch the list and return {result: "unchanged", sha256} or {result: "verified", sha256, list}.

    `list` is the verified text itself, so the caller keeps and parses the
    same bytes that were signed.

    `known_sha256` is the digest of the list the caller already verified: when
    the bytes are still those, nothing else is fetched. Otherwise the bundle is
    fetched from the signer's repository and every one of its attestations is
    tried; the list is accepted when one of them verifies.
    """
    data = get(url, timeout, MAX_LIST_BYTES)
    sha256 = hashlib.sha256(data).hexdigest()
    if known_sha256 and sha256 == known_sha256.lower():
        return {"result": "unchanged", "sha256": sha256}
    try:
        attestations = json.loads(get(bundle_url(signer_identity, sha256), timeout, MAX_BUNDLE_BYTES))["attestations"]
    except (ValueError, KeyError, TypeError) as error:
        raise AcceptedReleasesError(f"no readable attestation for the list: {error}") from None
    if not isinstance(attestations, list) or not attestations:
        raise AcceptedReleasesError("the signer's repository has no attestation for the list")
    reasons = []
    # One trust root for the whole refresh, and a bound on how many
    # attestations are tried, so a refresh cannot outlast the caller's timeout.
    check = verify or _verifier_with_one_trust_root()
    for attestation in attestations[:MAX_ATTESTATIONS]:
        try:
            check(data, attestation["bundle"], signer_identity)
        except (AcceptedReleasesError, KeyError, TypeError) as error:
            reasons.append(str(error))
            continue
        parse(data)  # refuse a signed list this gateway cannot read
        return {"result": "verified", "sha256": sha256, "list": data.decode("utf-8")}
    raise AcceptedReleasesError("; ".join(reasons))


def run(request: dict[str, Any]) -> dict[str, Any]:
    """The bridge's entry: {url, signer_identity, timeout_seconds?, known_sha256?} to load()'s result or a failure."""
    try:
        timeout = int(request.get("timeout_seconds") or 30)
        return load(
            str(request.get("url") or ""),
            str(request.get("signer_identity") or ""),
            timeout=timeout,
            known_sha256=request.get("known_sha256"),
        )
    except AcceptedReleasesError as error:
        return {"result": "failed", "reason": str(error)}
    except Exception as error:  # noqa: BLE001 - a fetch or library error is a failed refresh, never a crash
        return {"result": "failed", "reason": f"{type(error).__name__}: {error}"}
