"""Offline checks of the accepted-releases loader.

The fixture is a real list and its real Sigstore bundle, so the signature
checks run against the trust root shipped with the `sigstore` package and need
no network.
"""

from __future__ import annotations

import hashlib
import json
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts"))

from provider_verifier import accepted_releases as ar  # noqa: E402

FIXTURES = ROOT / "tests" / "fixtures" / "accepted_releases"
LIST = (FIXTURES / "accepted-releases.json").read_bytes()
ATTESTATIONS = (FIXTURES / "attestations.json").read_bytes()
SHA256 = hashlib.sha256(LIST).hexdigest()
URL = "https://lists.example/accepted-releases.json"
IDENTITY = (
    "https://github.com/Phala-Network/confidential-models/.github/workflows/accepted-releases.yml@refs/heads/main"
)


def OFFLINE(data: bytes, bundle: dict, identity: str) -> None:
    """verify_signature under the packaged trust root, so no test reaches the network."""
    from sigstore.verify import Verifier

    ar.verify_signature(data, bundle, identity, verifier=Verifier.production(offline=True))


def server(listing: bytes = LIST, attestations: bytes = ATTESTATIONS):
    """A `get` that serves the list at URL and the attestations where GitHub would, and records what was asked."""
    asked: list[str] = []

    def get(url: str, timeout: int, limit: int) -> bytes:
        asked.append(url)
        if url == URL:
            return listing
        if url == ar.bundle_url(IDENTITY, hashlib.sha256(listing).hexdigest()):
            return attestations
        raise ar.AcceptedReleasesError(f"{url} answered HTTP 404")

    return get, asked


class Signature(unittest.TestCase):
    def test_the_real_list_verifies_and_yields_its_compose_hashes(self):
        get, _ = server()
        got = ar.load(URL, IDENTITY, get=get, verify=OFFLINE)
        self.assertEqual((got["result"], got["sha256"]), ("verified", SHA256))
        self.assertEqual(got["list"].encode(), LIST)  # the signed bytes themselves, for the caller to keep
        parsed = ar.parse(LIST)
        self.assertEqual(parsed["sequence"], 2)
        workload = parsed["workloads"]["all-minilm-l6-v2"]
        self.assertEqual(workload["models"], ["sentence-transformers/all-minilm-l6-v2"])
        self.assertIs(workload["enforce"], False)
        self.assertEqual(
            workload["releases"],
            [
                {
                    "release": "all-minilm-l6-v2/2026-12-07",
                    "compose_hashes": ["eca03e7986aa3b87c045937fea17a04a374fbfffecb83ac3fd16bc9b36ae170a"],
                }
            ],
        )

    def test_another_workflow_branch_or_repository_is_not_the_signer(self):
        bundle = json.loads(ATTESTATIONS)["attestations"][0]["bundle"]
        for identity in (
            IDENTITY.replace("accepted-releases.yml", "release-publish.yml"),
            IDENTITY.replace("refs/heads/main", "refs/heads/next"),
            IDENTITY.replace("Phala-Network/confidential-models", "Phala-Network/another"),
        ):
            with self.subTest(identity), self.assertRaises(ar.AcceptedReleasesError):
                OFFLINE(LIST, bundle, identity)

    def test_changed_bytes_do_not_verify(self):
        bundle = json.loads(ATTESTATIONS)["attestations"][0]["bundle"]
        changed = LIST.replace(b'"enforce": false', b'"enforce": true')
        self.assertNotEqual(changed, LIST)
        with self.assertRaisesRegex(ar.AcceptedReleasesError, "not about these bytes"):
            OFFLINE(changed, bundle, IDENTITY)

    def test_a_list_served_with_another_lists_attestation_is_refused(self):
        changed = LIST.replace(b'"sequence": 2', b'"sequence": 3')
        self.assertNotEqual(changed, LIST)
        get, _ = server(listing=changed)  # GitHub would have no attestation for these bytes; serve the old one
        with self.assertRaises(ar.AcceptedReleasesError):
            ar.load(URL, IDENTITY, get=get, verify=OFFLINE)

    def test_no_attestation_or_a_broken_one_is_refused(self):
        for attestations in (b'{"attestations": []}', b"{}", b"not json", b'{"attestations": [{"bundle": {}}]}'):
            get, _ = server(attestations=attestations)
            with self.subTest(attestations), self.assertRaises(ar.AcceptedReleasesError):
                ar.load(URL, IDENTITY, get=get, verify=OFFLINE)

    def test_malformed_statement_in_first_attestation_falls_through_to_valid_one(self):
        class FakeVerifier:
            def verify_dsse(self, bundle, wanted):
                return ("application/vnd.in-toto+json", b'{"subject":[{"digest":null}]}')

        with self.assertRaises(ar.AcceptedReleasesError):
            ar.verify_signature(LIST, {"dummy": True}, IDENTITY, verifier=FakeVerifier())

        valid_bundle = json.loads(ATTESTATIONS)["attestations"][0]["bundle"]
        two = json.dumps({"attestations": [{"bundle": {}}, {"bundle": valid_bundle}]}).encode()
        get, _ = server(attestations=two)
        got = ar.load(URL, IDENTITY, get=get, verify=OFFLINE)
        self.assertEqual((got["result"], got["sha256"]), ("verified", SHA256))


class Fetching(unittest.TestCase):
    def test_an_unchanged_list_needs_no_attestation(self):
        get, asked = server()
        self.assertEqual(ar.load(URL, IDENTITY, known_sha256=SHA256.upper(), get=get), {"result": "unchanged", "sha256": SHA256})
        self.assertEqual(asked, [URL])

    def test_the_attestation_comes_from_the_signers_repository(self):
        self.assertEqual(
            ar.bundle_url(IDENTITY, "ab" * 32),
            "https://api.github.com/repos/Phala-Network/confidential-models/attestations/sha256:" + "ab" * 32,
        )
        for identity in ("", "https://example.com/x", IDENTITY.replace("refs/heads/main", "refs/tags/v1"), IDENTITY + "/../x"):
            with self.subTest(identity), self.assertRaises(ar.AcceptedReleasesError):
                ar.bundle_url(identity, "ab" * 32)

    def test_only_https_is_fetched(self):
        from types import SimpleNamespace
        from unittest.mock import patch

        with self.assertRaisesRegex(ar.AcceptedReleasesError, "not an https URL"):
            ar.fetch("http://lists.example/accepted-releases.json", 5, 10)

        class FakeResponse:
            url = "https://final.example/list.json"
            status_code = 200
            history = [SimpleNamespace(url="http://downgraded.example/list.json")]

            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

        with patch("requests.get", return_value=FakeResponse()):
            with self.assertRaisesRegex(ar.AcceptedReleasesError, "redirected off https"):
                ar.fetch("https://start.example/list.json", 5, 10)


class TrustRoot(unittest.TestCase):
    def test_the_packaged_root_is_used_when_sigstore_cannot_be_reached(self):
        from unittest.mock import patch

        from sigstore.verify import Verifier

        real = Verifier.production
        asked = []

        def production(offline: bool = False):
            asked.append(offline)
            if not offline:
                raise OSError("no route to Sigstore")
            return real(offline=True)

        with patch.object(Verifier, "production", staticmethod(production)):
            bundle = json.loads(ATTESTATIONS)["attestations"][0]["bundle"]
            ar.verify_signature(LIST, bundle, IDENTITY)
        self.assertEqual(asked, [False, True])


class Bridge(unittest.TestCase):
    def test_a_failure_is_a_result_not_a_crash(self):
        got = ar.run({"url": "http://lists.example/x", "signer_identity": IDENTITY})
        self.assertEqual(got["result"], "failed")
        self.assertIn("not an https URL", got["reason"])
        self.assertEqual(ar.run({})["result"], "failed")


class Parsing(unittest.TestCase):
    def good(self) -> dict:
        return json.loads(LIST)

    def test_malformed_lists_are_refused(self):
        def no_enforce(d): del d["workloads"]["all-minilm-l6-v2"]["enforce"]
        def text_enforce(d): d["workloads"]["all-minilm-l6-v2"]["enforce"] = "true"
        def bad_hash(d): d["workloads"]["all-minilm-l6-v2"]["releases"][0]["apps"][0]["compose_hash"] = "6CBD"
        def bad_app_id(d): d["workloads"]["all-minilm-l6-v2"]["releases"][0]["apps"][0]["app_id"] = "0xe468"
        def no_kms(d): d["workloads"]["all-minilm-l6-v2"]["releases"][0]["apps"][0]["kms"] = ""
        def extra_app_key(d): d["workloads"]["all-minilm-l6-v2"]["releases"][0]["apps"][0]["node"] = "x"
        def hashes_by_name(d): d["workloads"]["all-minilm-l6-v2"]["releases"][0] = {
            "release": "all-minilm-l6-v2/2026-12-07", "compose_hashes": {"node": "eca0" + "0" * 60}}
        def no_models(d): d["workloads"]["all-minilm-l6-v2"]["models"] = "x"
        def old_schema(d): d["schema"] = "accepted-releases/v0"
        def no_sequence(d): d["sequence"] = True
        for change in (no_enforce, text_enforce, bad_hash, bad_app_id, no_kms, extra_app_key, hashes_by_name, no_models,
                       old_schema, no_sequence):
            document = self.good()
            change(document)
            with self.subTest(change.__name__), self.assertRaises(ar.AcceptedReleasesError):
                ar.parse(json.dumps(document).encode())
        with self.assertRaises(ar.AcceptedReleasesError):
            ar.parse(b"[")

    def test_a_workload_may_have_no_release(self):
        document = self.good()
        document["workloads"]["all-minilm-l6-v2"]["releases"] = []
        self.assertEqual(ar.parse(json.dumps(document).encode())["workloads"]["all-minilm-l6-v2"]["releases"], [])


if __name__ == "__main__":
    unittest.main()
