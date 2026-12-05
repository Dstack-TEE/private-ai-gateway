"""Offline tests for scripts/gateway_release_attestation.py with a stubbed `gh`."""

import base64
from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

from cryptography import x509
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.hazmat.primitives.serialization import Encoding
from cryptography.x509.oid import NameOID

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "scripts"))
import gateway_release_attestation as gra  # noqa: E402

REPO = "Dstack-TEE/private-ai-gateway"
TAG = "gateway-rapid-2026-12-02-2"
FILES = {name: f"{name} of {TAG}\n".encode() for name in gra.ASSETS}
DIGESTS = {name: hashlib.sha256(data).hexdigest() for name, data in FILES.items()}
OURS = f"https://github.com/{REPO}/{gra.WORKFLOW}@{gra.SIGNER_REF}"


def certificate(uri):
    key = ec.generate_private_key(ec.SECP256R1())
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "test")])
    now = datetime.now(timezone.utc)
    cert = (x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(key.public_key())
            .serial_number(1).not_valid_before(now).not_valid_after(now + timedelta(minutes=10))
            .add_extension(x509.SubjectAlternativeName([x509.UniformResourceIdentifier(uri)]), critical=True)
            .sign(key, hashes.SHA256()))
    return base64.b64encode(cert.public_bytes(Encoding.DER)).decode()


def attestation(uri, log_index, *, tag=TAG, digests=DIGESTS):
    statement = {
        "_type": "https://in-toto.io/Statement/v1",
        "subject": [{"name": name, "digest": {"sha256": digest}} for name, digest in digests.items()],
        "predicateType": gra.PREDICATE_TYPE,
        "predicate": {"purl": f"pkg:github/{REPO}@{tag}", "tag": tag},
    }
    material = {"certificate": {"rawBytes": certificate(uri)}}
    if log_index is not None:
        material["tlogEntries"] = [{"logIndex": str(log_index)}]
    return {"bundle": {"dsseEnvelope": {"payload": base64.b64encode(json.dumps(statement).encode()).decode()},
                       "verificationMaterial": material}}


def release(tag=TAG, body="Release notes.\n", immutable=True, draft=False):
    return {"tag_name": tag, "draft": draft, "immutable": immutable, "body": body,
            "assets": [{"name": name, "digest": f"sha256:{DIGESTS[name]}"} for name in gra.ASSETS]}


class FakeGitHub:
    """Serves releases and records note edits the way the script calls `gh`."""

    def __init__(self, releases, records=()):
        self.releases = {item["tag_name"]: item for item in releases}
        self.records = list(records)
        self.edits = []

    def gh(self, *args):
        if args[:2] == ("api", f"repos/{REPO}/releases?per_page={gra.SCAN_LIMIT}"):
            return json.dumps(list(self.releases.values()))
        if args[0] == "api" and args[1].startswith(f"repos/{REPO}/releases/tags/"):
            return json.dumps(self.releases[args[1].rsplit("/", 1)[1]])
        if args[:2] == ("release", "edit"):
            tag, notes = args[2], Path(args[args.index("--notes-file") + 1]).read_text()
            assert "--latest=false" in args
            self.releases[tag]["body"] = notes
            self.edits.append(tag)
            return ""
        raise AssertionError(f"unexpected gh call: {args}")

    def attestations(self, digest):
        return self.records


class ReleaseAttestationTest(unittest.TestCase):
    def setUp(self):
        patcher = patch.dict(os.environ, {"GH_REPO": REPO, "GITHUB_OUTPUT": ""})
        patcher.start()
        self.addCleanup(patcher.stop)

    def use(self, github):
        for name in ("gh", "attestations"):
            patcher = patch.object(gra, name, getattr(github, name))
            patcher.start()
            self.addCleanup(patcher.stop)

    def test_find_record_takes_this_workflows_earliest_entry(self):
        github = FakeGitHub([], [
            attestation("https://dotcom.releases.github.com", None),
            attestation(OURS, 900),
            attestation(OURS, 700),
            attestation(f"https://github.com/{REPO}/{gra.WORKFLOW}@refs/heads/other", 100),
        ])
        self.use(github)
        self.assertEqual(gra.find_record(TAG, DIGESTS)[0], 700)

    def test_find_record_without_one_from_this_workflow(self):
        self.use(FakeGitHub([], [attestation("https://dotcom.releases.github.com", None)]))
        self.assertIsNone(gra.find_record(TAG, DIGESTS))

    def test_find_record_rejects_a_record_for_other_files(self):
        other = {**DIGESTS, "docker-compose.yml": "0" * 64}
        self.use(FakeGitHub([], [attestation(OURS, 700, digests=other)]))
        with self.assertRaisesRegex(ValueError, "covers different files"):
            gra.find_record(TAG, DIGESTS)

    def test_plan_selects_releases_that_need_work(self):
        done = release("gateway-stable-2026-12-01")
        done["body"] = gra.with_section(done["body"], gra.render_section(700, DIGESTS))
        github = FakeGitHub([
            release(),
            done,
            release("gateway-rapid-2026-12-01", immutable=False),
            release("gateway-prod-2026-11-23"),
            release("desktop-v0.13.0"),
            release("gateway-rapid-2026-12-03", draft=True),
        ])
        self.use(github)
        with patch.object(gra, "find_record", lambda tag, digests: None if tag == TAG else (700, {})):
            self.assertEqual(gra.plan(""), [TAG])

    def test_plan_rejects_an_unknown_tag(self):
        self.use(FakeGitHub([]))
        with self.assertRaisesRegex(ValueError, "not a gateway-stable"):
            gra.plan("desktop-v0.13.0")

    def test_notes_are_added_once_and_restored_after_a_rerender(self):
        github = FakeGitHub([release()])
        self.use(github)
        with tempfile.TemporaryDirectory() as directory:
            assets = Path(directory)
            for name, data in FILES.items():
                (assets / name).write_bytes(data)
            gra.update_notes(TAG, assets, 700)
            body = github.releases[TAG]["body"]
            self.assertTrue(body.startswith("Release notes.\n\n" + gra.START))
            self.assertIn("https://search.sigstore.dev/?logIndex=700", body)
            self.assertIn(f"--signer-workflow {REPO}/{gra.WORKFLOW}@refs/heads/main", body)
            for digest in DIGESTS.values():
                self.assertIn(f"https://search.sigstore.dev/?hash={digest}", body)

            gra.update_notes(TAG, assets, 700)
            self.assertEqual(github.edits, [TAG])

            github.releases[TAG]["body"] = "Re-rendered notes.\n"
            gra.update_notes(TAG, assets, 700)
            self.assertEqual(github.edits, [TAG, TAG])
            self.assertEqual(github.releases[TAG]["body"], body.replace("Release notes.", "Re-rendered notes."))

    def test_stale_and_duplicate_sections_become_one_current_section(self):
        current = gra.render_section(700, DIGESTS)
        stale = gra.render_section(1, DIGESTS)
        body = f"Intro.\n\n{stale}\n\nMiddle.\n\n{stale}\n"
        self.assertEqual(gra.with_section(body, current), f"Intro.\n\n{current}\n\nMiddle.\n")
        self.assertEqual(gra.with_section("", current), current + "\n")


if __name__ == "__main__":
    unittest.main()
