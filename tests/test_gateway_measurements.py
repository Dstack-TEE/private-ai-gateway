"""Sanitized public evidence and offline release/HTTP regression tests.

The fixture is based on a report captured from tee.redpill.ai on 2026-11-05.
It contains an example Compose, only the runtime events needed for extraction
plus a synthetic event after system-ready, and an unsigned quote header and
body with the corresponding replay results.
"""

import copy
from contextlib import redirect_stderr, redirect_stdout
from datetime import datetime, timedelta, timezone
import hashlib
import io
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import requests
import yaml
from cryptography import x509
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from cryptography.x509.oid import NameOID
from eth_keys import keys
from eth_utils import keccak

from scripts import gateway_measurements as gm

FIXTURES = Path(__file__).parent / "fixtures"
REPORT = gm.read_json(FIXTURES / "gateway-attestation.json")
EXPECTED = gm.read_json(FIXTURES / "gateway-measurements.json")
LEGACY = gm.read_json(FIXTURES / "gateway-measurements-v1.json")
RELEASE = EXPECTED["release"]
# A different root, for drift tests.
OTHER_K256_ROOT = keys.PrivateKey(b"\x99" * 32).public_key.to_compressed_bytes().hex()
# The sanitized fixture's custody chains are signed by this throwaway key .
FIXTURE_K256_ROOT = keys.PrivateKey(b"\x11" * 32).public_key.to_compressed_bytes().hex()


def release(snapshot=EXPECTED, *, prerelease=False, published_at=None):
    tag = snapshot["release"]
    return {
        "tag_name": tag, "draft": False, "prerelease": prerelease,
        "published_at": published_at or ("2026-11-06T00:00:00Z" if prerelease else "2026-11-05T00:58:29Z"),
        "assets": [{"name": "measurements.json", "browser_download_url": f"https://fixture.invalid/{tag}.json"}],
    }


def update_quote_replay(report):
    evidence = report["attestation"]["evidence"]
    quote = bytearray.fromhex(evidence["quote"])
    registers = [bytes(48) for _ in range(4)]
    for event in evidence["event_log"]:
        imr = event["imr"]
        registers[imr] = hashlib.sha384(registers[imr] + bytes.fromhex(event["digest"])).digest()
    for i, register in enumerate(registers):
        quote[48 + 328 + i * 48:48 + 376 + i * 48] = register
    evidence["quote"] = quote.hex()


class MeasurementsTests(unittest.TestCase):
    def test_sanitized_public_evidence_and_output_files(self):
        actual, app, compose = gm.extract(REPORT, RELEASE)
        self.assertEqual(actual, EXPECTED)
        self.assertEqual(hashlib.sha256(app.encode()).hexdigest(), EXPECTED["app"]["compose_hash"])
        self.assertEqual(json.loads(app)["docker_compose_file"], compose)
        for tag in (RELEASE, "gateway-stable-2026-11-04", "gateway-rapid-2026-11-04-2"):
            with self.subTest(tag=tag), tempfile.TemporaryDirectory(prefix="extract-") as out:
                with redirect_stdout(io.StringIO()):
                    result = gm.main(["extract", "--attestation", str(FIXTURES / "gateway-attestation.json"),
                                      "--release", tag, "--out", out])
                self.assertEqual(result, 0)
                self.assertEqual(gm.read_json(Path(out) / "measurements.json"), {**EXPECTED, "release": tag})
                self.assertEqual((Path(out) / "app_compose.json").read_text(), app)
                self.assertEqual((Path(out) / "docker-compose.yml").read_text(), compose)

    def test_extract_and_render_only_selected_domains(self):
        with tempfile.TemporaryDirectory(prefix="extract-") as out, redirect_stdout(io.StringIO()):
            args = ["extract", "--attestation", str(FIXTURES / "gateway-attestation.json"),
                    "--release", RELEASE, "--domains", "tee.redpill.ai,api.redpill.ai", "--out", out]
            self.assertEqual(gm.main(args), 0)
            snapshot = gm.read_json(Path(out) / "measurements.json")
        domains = ["api.redpill.ai", "tee.redpill.ai"]
        self.assertEqual(snapshot, {**EXPECTED, "domains": domains,
                                    "tls": {hostname: EXPECTED["tls"][hostname] for hostname in domains}})
        self.assertNotIn("inference.phala.com", gm.render(snapshot))

    def test_extract_rejects_domain_absent_from_keyset(self):
        with tempfile.TemporaryDirectory(prefix="extract-") as out, redirect_stderr(io.StringIO()) as error:
            args = ["extract", "--attestation", str(FIXTURES / "gateway-attestation.json"),
                    "--release", RELEASE, "--domains", "tee.redpill.ai,missing.example.com", "--out", out]
            self.assertEqual(gm.main(args), 1)
            self.assertIn("domain absent from attested TLS keyset: missing.example.com", error.getvalue())
            self.assertEqual(list(Path(out).iterdir()), [])

    def test_extract_rejects_invalid_release_tags(self):
        for tag in ("gateway-beta-2026-11-04", "gateway-rapid-2026-11-04-0"):
            with self.subTest(tag=tag), self.assertRaisesRegex(ValueError, "invalid gateway release tag"):
                gm.extract(REPORT, tag)

    def test_event_log_and_vm_json_strings(self):
        report = copy.deepcopy(REPORT)
        evidence = report["attestation"]["evidence"]
        evidence["event_log"] = json.dumps(evidence["event_log"])
        evidence["vm_config"] = json.loads(evidence["vm_config"])
        self.assertEqual(gm.extract(report, RELEASE)[0], EXPECTED)

    def test_stripped_event_log_extracts_the_same_measurements(self):
        report = copy.deepcopy(REPORT)
        for event in report["attestation"]["evidence"]["event_log"]:
            if event["imr"] == 3:
                event["digest"] = ""
            else:
                event["event_payload"] = ""
        self.assertEqual(gm.extract(report, RELEASE)[0], EXPECTED)

    def test_rejects_wrong_runtime_digest_even_if_replay_matches(self):
        report = copy.deepcopy(REPORT)
        event = report["attestation"]["evidence"]["event_log"][-1]
        event["digest"] = "00" * 48
        update_quote_replay(report)
        with self.assertRaisesRegex(ValueError, "event payload digest mismatch"):
            gm.extract(report, RELEASE)

    def test_rejects_replay_mismatch_for_each_register(self):
        for imr in range(4):
            with self.subTest(imr=imr):
                report = copy.deepcopy(REPORT)
                quote = bytearray.fromhex(report["attestation"]["evidence"]["quote"])
                quote[48 + 328 + imr * 48] ^= 1
                report["attestation"]["evidence"]["quote"] = quote.hex()
                with self.assertRaisesRegex(ValueError, f"event log RTMR{imr}"):
                    gm.extract(report, RELEASE)

    def test_rejects_changed_compose_and_event_payload_substitution(self):
        report = copy.deepcopy(REPORT)
        report["attestation"]["evidence"]["app_compose"] += " "
        with self.assertRaisesRegex(ValueError, r"sha256\(app_compose\)"):
            gm.extract(report, RELEASE)
        report = copy.deepcopy(REPORT)
        event = next(event for event in report["attestation"]["evidence"]["event_log"]
                     if event.get("event") == "compose-hash")
        event["event_payload"] = "00" * 32
        with self.assertRaisesRegex(ValueError, "event payload digest mismatch"):
            gm.extract(report, RELEASE)

    def test_rejects_duplicate_boot_event_even_if_replay_matches(self):
        report = copy.deepcopy(REPORT)
        events = report["attestation"]["evidence"]["event_log"]
        compose_event = next(event for event in events if event.get("event") == "compose-hash")
        events.insert(events.index(compose_event), copy.deepcopy(compose_event))
        update_quote_replay(report)
        with self.assertRaisesRegex(ValueError, "duplicate boot event"):
            gm.extract(report, RELEASE)

    def test_rejects_unmeasured_os_image_and_false_provenance(self):
        report = copy.deepcopy(REPORT)
        vm = json.loads(report["attestation"]["evidence"]["vm_config"])
        vm["os_image_hash"] = "00" * 32
        report["attestation"]["evidence"]["vm_config"] = vm
        with self.assertRaisesRegex(ValueError, "VM OS image hash"):
            gm.extract(report, RELEASE)
        report = copy.deepcopy(REPORT)
        report["attestation"]["source_provenance"]["repo_commit"] = "00" * 20
        with self.assertRaisesRegex(ValueError, "source_provenance"):
            gm.extract(report, RELEASE)

    def test_rejects_unsupported_and_truncated_quotes(self):
        for quote in ("00", "00" * 1000, "zz"):
            report = copy.deepcopy(REPORT)
            report["attestation"]["evidence"]["quote"] = quote
            with self.subTest(quote=quote[:4]), self.assertRaises(ValueError):
                gm.extract(report, RELEASE)

    def test_prediction_hashes_canonical_app_and_updates_source_and_image(self):
        compose = json.loads(REPORT["attestation"]["evidence"]["app_compose"])["docker_compose_file"]
        compose = compose.replace(EXPECTED["app"]["repo_commit"], "ab" * 20)
        compose = compose.replace(EXPECTED["app"]["launcher_image"],
                                  "ghcr.io/redpill-ai/private-ai-launcher@sha256:" + "cd" * 32)
        compose += "\n# Unicode comment: café\n"
        actual, app, rendered_compose = gm.extract(REPORT, "gateway-prod-2026-11-06", compose)
        self.assertEqual(rendered_compose, compose)
        self.assertEqual(app, json.dumps(json.loads(app), sort_keys=True, separators=(",", ":"), ensure_ascii=False))
        self.assertEqual(actual["app"]["compose_hash"], hashlib.sha256(app.encode()).hexdigest())
        self.assertEqual(actual["app"]["repo_commit"], "ab" * 20)
        self.assertEqual(actual["app"]["launcher_image"].split(":")[-1], "cd" * 32)
        for key in ("os", "kms", "tls"):
            self.assertEqual(actual[key], EXPECTED[key])
        # Mapping-style Compose environments are also supported by YAML.
        document = yaml.safe_load(compose)
        launcher = document["services"]["launcher"]
        launcher["environment"] = dict(entry.split("=", 1) for entry in launcher["environment"])
        self.assertEqual(gm.compose_identity(yaml.safe_dump(document))["repo_commit"], "ab" * 20)

    def test_render_contains_all_values_and_cli_reads_fixture(self):
        rendered = gm.render(EXPECTED)
        self.assertTrue(rendered.startswith("| Measurement | Value |\n"))
        for group, fields in gm.FIELDS.items():
            for field in fields:
                self.assertIn(f"| {group}.{field} | `{EXPECTED[group][field]}` |", rendered)
        for hostname, fingerprint in EXPECTED["tls"].items():
            self.assertIn(f"| tls.{hostname} | `{fingerprint}` |", rendered)
        output = io.StringIO()
        with redirect_stdout(output):
            self.assertEqual(gm.main(["render", str(FIXTURES / "gateway-measurements.json")]), 0)
        self.assertEqual(output.getvalue(), rendered)

    def test_schema_rejects_missing_fields_and_tls_domain_mismatch(self):
        for group in ("app", "kms", "os", "tls"):
            snapshot = copy.deepcopy(EXPECTED)
            snapshot[group].pop(next(iter(snapshot[group])))
            with self.subTest(group=group), self.assertRaises(ValueError):
                gm.validate(snapshot)

    def test_resolve_retains_original_http_host_tls_sni_and_verification(self):
        adapter = gm.ResolveAdapter("tee.redpill.ai", "192.0.2.1")
        try:
            request = requests.Request("GET", "https://tee.redpill.ai/v1/aci/attestation").prepare()
            host, pool = adapter.build_connection_pool_key_attributes(request, True)
            adapter.add_headers(request)
            self.assertEqual(host["host"], "192.0.2.1")
            self.assertEqual(pool["server_hostname"], "tee.redpill.ai")
            self.assertEqual(pool["assert_hostname"], "tee.redpill.ai")
            self.assertEqual(pool["cert_reqs"], "CERT_REQUIRED")
            self.assertEqual(request.headers["Host"], "tee.redpill.ai")
        finally:
            adapter.close()

    def test_fetch_reads_peer_spki_from_same_connection_before_reading_body(self):
        key = ec.generate_private_key(ec.SECP256R1())
        name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "tee.redpill.ai")])
        now = datetime.now(timezone.utc)
        certificate = (x509.CertificateBuilder().subject_name(name).issuer_name(name)
                       .public_key(key.public_key()).serial_number(1)
                       .not_valid_before(now - timedelta(minutes=1))
                       .not_valid_after(now + timedelta(minutes=1)).sign(key, hashes.SHA256()))
        der = certificate.public_bytes(Encoding.DER)
        expected = hashlib.sha256(key.public_key().public_bytes(Encoding.DER, PublicFormat.SubjectPublicKeyInfo)).hexdigest()
        observed = []
        def getpeercert(*, binary_form):
            self.assertTrue(binary_form)
            observed.append("peer certificate")
            return der
        def read_body():
            self.assertEqual(observed, ["peer certificate"])
            return REPORT
        response = requests.Response()
        response.status_code = 200
        response._content_consumed = True
        response.raw = SimpleNamespace(connection=SimpleNamespace(sock=SimpleNamespace(getpeercert=getpeercert)),
                                       release_conn=lambda: None)
        with patch.object(requests.Session, "get", return_value=response) as get, patch.object(response, "json", read_body):
            report, actual = gm.fetch_attestation("https://tee.redpill.ai", "tee.redpill.ai:192.0.2.1")
        self.assertIs(report, REPORT)
        self.assertEqual(actual, expected)
        self.assertEqual(get.call_count, 1)
        self.assertTrue(get.call_args.kwargs["stream"])
        with self.assertRaisesRegex(ValueError, "TLS peer certificate unavailable"):
            gm.peer_spki(SimpleNamespace(raw=None))

    def test_malformed_event_struct_is_clean_error_on_extract(self):
        report = copy.deepcopy(REPORT)
        event = next(event for event in report["attestation"]["evidence"]["event_log"] if event.get("event") == "compose-hash")
        event["event_type"] = -1
        with tempfile.TemporaryDirectory() as out:
            attestation = Path(out) / "malformed.json"
            attestation.write_text(json.dumps(report))
            error = io.StringIO()
            with redirect_stderr(error):
                self.assertEqual(gm.main(["extract", "--attestation", str(attestation), "--release", RELEASE, "--out", out]), 1)
            self.assertIn("error:", error.getvalue())
            self.assertNotIn("Traceback", error.getvalue())


class ReleaseNotesTests(unittest.TestCase):
    maxDiff = None

    def render_cli(self, *args):
        with redirect_stdout(io.StringIO()) as output, redirect_stderr(io.StringIO()) as error:
            result = gm.main(list(args))
        self.assertEqual(result, 0, error.getvalue())
        return output.getvalue()

    def test_stable_notice_compares_legacy_values_and_formats_the_window(self):
        old = copy.deepcopy(LEGACY)
        old["release"] = "gateway-prod-2026-05-31"
        new = copy.deepcopy(EXPECTED)
        new["release"] = "gateway-stable-2026-06-01"
        # Release notes name the app contract chain, so use the published Base KMS CA.
        old["kms"]["root_key"] = new["kms"]["ca_public_key"] = gm.BASE_KMS_CA
        new["app"]["compose_hash"] = "ab" * 32
        removed_domain = "inference.phala.com"
        new["domains"].remove(removed_domain)
        del new["tls"][removed_domain]
        changes = "- Update the gateway.\n- Keep existing clients supported.\n"
        reason = "This release has a shortened notice period to apply security fixes sooner."
        raw_compose = b"services: {}\r\n"
        with tempfile.TemporaryDirectory() as tmp:
            previous = Path(tmp) / "previous.json"
            current = Path(tmp) / "measurements.json"
            changes_file = Path(tmp) / "changes.md"
            compose_file = Path(tmp) / "docker-compose.yml"
            previous.write_text(gm.json_text(old), encoding="utf-8")
            current.write_text(gm.json_text(new), encoding="utf-8")
            changes_file.write_text(changes, encoding="utf-8")
            compose_file.write_bytes(raw_compose)
            args = (
                "render", str(current), "--format", "stable-notice", "--previous", str(previous),
                "--changes-file", str(changes_file), "--docker-compose", str(compose_file),
                "--window-start", "2026-06-01T23:00:00Z", "--window-end", "2026-06-02T02:00:00Z",
            )
            notice = self.render_cli(*args, "--shortened-notice-reason", reason)
            self.assertNotIn("shortened notice period", self.render_cli(*args))
        self.assertIn("Stable channel measurements for the RedPill gateway (`api.redpill.ai`, `tee.redpill.ai`).", notice)
        self.assertIn("scheduled for 2026-06-01 16:00–19:00 PDT (2026-06-01 23:00 UTC–2026-06-02 02:00 UTC)", notice)
        self.assertIn(f"[{old['release']}](https://github.com/Dstack-TEE/private-ai-gateway/releases/tag/{old['release']})",
                      notice)
        self.assertIn(f"\n\n{reason}\n\n", notice)
        self.assertIn(f"### What changes\n\n{changes}\n### Measurements", notice)
        self.assertIn(f"| Value | Current ([{old['release']}]", notice)
        self.assertIn(") | Scheduled |\n", notice)
        self.assertIn(
            f"| Compose hash `sha256(app_compose)` | `{old['app']['compose_hash']}` | "
            f"`{new['app']['compose_hash']}` (**new**) |", notice,
        )
        self.assertIn(f"| KMS CA public key (P-256) | `{old['kms']['root_key']}` | Unchanged |", notice)
        self.assertIn(f"| KMS root public key (secp256k1) | — | `{new['kms']['k256_public_key']}` |", notice)
        self.assertIn(f"| TLS SPKI SHA-256 · {removed_domain} | `{old['tls'][removed_domain]}` | — |", notice)
        self.assertIn(f"The raw compose file's SHA-256 is `{hashlib.sha256(raw_compose).hexdigest()}`", notice)

    def assert_published_notes(self, tag, previous, note_format, rolled_out_at, raw_compose_hash,
                               *, short_notice=False, extra=()):
        fixtures = FIXTURES / "gateway-release-notes"
        published = (fixtures / f"{tag}.md.txt").read_text(encoding="utf-8")
        introduction, _, body = published.partition("### What changes\n\n")
        changes, _, _ = body.partition("\n\n### Measurements")
        if short_notice:
            reason = introduction.split("\n\n")[2]
            extra = (*extra, "--shortened-notice-reason", reason)
        with tempfile.TemporaryDirectory() as tmp:
            changes_file = Path(tmp) / "changes.md"
            changes_file.write_text(changes + "\n", encoding="utf-8")
            notes = self.render_cli(
                "render", str(fixtures / f"{tag}.json"), "--format", note_format,
                "--previous", str(fixtures / f"{previous}.json"), "--changes-file", str(changes_file),
                "--rolled-out-at", rolled_out_at, "--previous-hash-state", "rollback",
                "--docker-compose-sha256", raw_compose_hash, *extra,
            )
        self.assertEqual(notes.rstrip(), published.rstrip())

    def test_rolled_out_stable_notes_match_published_release(self):
        self.assert_published_notes(
            "gateway-stable-2026-12-01", "gateway-prod-2026-11-23", "stable-release", "2026-12-01T09:47:00-08:00",
            "2c5c1848dbda792b0212f80c46beb35a1fa40b3883d1cfbd60d6dcb9fde030e4", short_notice=True,
            extra=("--window-start", "2026-12-01T07:00:00-08:00", "--window-end", "2026-12-01T11:00:00-08:00"),
        )

    def test_rapid_notes_match_published_release(self):
        self.assert_published_notes(
            "gateway-rapid-2026-12-01-3", "gateway-rapid-2026-12-01-2", "rapid-release", "2026-12-01T05:59:00-08:00",
            "4c730d7177e89262d71b1cdbb6140eafc05c183cbc1e15a256e3f8ca9a451648",
        )

    def render_stable_release(self, previous, new):
        with tempfile.TemporaryDirectory() as tmp:
            paths = {name: Path(tmp) / f"{name}.json" for name in ("previous", "measurements")}
            paths["previous"].write_text(gm.json_text(previous), encoding="utf-8")
            paths["measurements"].write_text(gm.json_text(new), encoding="utf-8")
            changes_file = Path(tmp) / "changes.md"
            changes_file.write_text("- Move to the fast-eth KMS.\n", encoding="utf-8")
            return self.render_cli(
                "render", str(paths["measurements"]), "--format", "stable-release",
                "--previous", str(paths["previous"]), "--changes-file", str(changes_file),
                "--rolled-out-at", "2026-12-10T09:47:00-08:00", "--previous-hash-state", "rollback",
                "--docker-compose-sha256", "ab" * 32,
            )

    def fast_eth_snapshot(self, release):
        snapshot = gm.read_json(FIXTURES / "gateway-release-notes" / "gateway-stable-2026-12-01.json")
        snapshot["release"] = release
        snapshot["kms"]["ca_public_key"] = gm.FAST_ETHEREUM_KMS_CA.upper()
        snapshot["app"]["app_id"] = "fc" * 20
        return snapshot

    def test_base_to_fast_eth_release_names_each_app_contract_chain(self):
        old = gm.read_json(FIXTURES / "gateway-release-notes" / "gateway-stable-2026-12-01.json")
        new = self.fast_eth_snapshot("gateway-stable-2026-12-10")
        notes = self.render_stable_release(old, new)
        self.assertIn(f"| App ID (app contract) | `{old['app']['app_id']}` (Base, chain 8453) | "
                      f"`{new['app']['app_id']}` (Ethereum, chain 1) |", notes)
        self.assertIn(f"| KMS CA public key (P-256) | `{old['kms']['ca_public_key']}` | "
                      f"`{new['kms']['ca_public_key']}` |", notes)
        self.assertIn("Check the on-chain allowlist on Ethereum:", notes)
        self.assertIn(f"curl -s https://ethereum-rpc.publicnode.com -H 'content-type: application/json' "
                      f"-d '{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_call\",\"params\":[{{\"to\":"
                      f"\"0x{new['app']['app_id']}\"", notes)
        self.assertNotIn("mainnet.base.org", notes)

    def test_same_chain_release_keeps_the_single_app_id_label(self):
        notes = self.render_stable_release(self.fast_eth_snapshot("gateway-stable-2026-12-10"),
                                           self.fast_eth_snapshot("gateway-stable-2026-12-11"))
        self.assertIn("| App ID (Ethereum app contract, chain 1) | `" + "fc" * 20 + "` | Unchanged |", notes)

    def test_release_notes_reject_an_unknown_kms_ca(self):
        old = gm.read_json(FIXTURES / "gateway-release-notes" / "gateway-stable-2026-12-01.json")
        new = self.fast_eth_snapshot("gateway-stable-2026-12-10")
        for snapshot in (old, new):
            with self.subTest(release=snapshot["release"]):
                previous, current = copy.deepcopy(old), copy.deepcopy(new)
                target = previous if snapshot is old else current
                target["kms"]["ca_public_key"] = EXPECTED["kms"]["ca_public_key"]
                with self.assertRaisesRegex(AssertionError, "no known app contract chain"):
                    self.render_stable_release(previous, current)

    def test_status_reports_the_window_and_removed_previous_hash(self):
        status = self.render_cli(
            "status", "--previous", str(FIXTURES / "gateway-measurements.json"),
            "--rolled-out-at", "2026-12-01T09:47:00-08:00", "--previous-hash-state", "removed",
            "--window-start", "2026-12-01T15:00:00Z", "--window-end", "2026-12-01T19:00:00Z",
        )
        self.assertIn("rolled out on 2026-12-01 09:47 PST (rollout window 07:00–11:00 PST).", status)
        self.assertTrue(status.endswith(
            f"You can remove its compose hash `{EXPECTED['app']['compose_hash']}` from your allowlist; "
            "it is no longer allowed on-chain.\n"
        ))

    def test_superseded_banner_supports_both_hash_states(self):
        tag = "gateway-stable-2026-12-01"
        for state, wording in (("rollback", "stays allowed on-chain for a short rollback period"),
                               ("removed", "is no longer allowed on-chain")):
            with self.subTest(state=state):
                banner = self.render_cli("superseded", "--release", tag, "--rolled-out-at", "2026-12-01T17:47:00Z",
                                         "--previous-hash-state", state)
                self.assertEqual(
                    banner, f"**Superseded** by [{tag}](https://github.com/Dstack-TEE/private-ai-gateway/releases/tag/{tag}), "
                    f"rolled out on 2026-12-01 09:47 PST. The compose hash below {wording}.\n",
                )

    def test_status_rejects_incomplete_and_reversed_windows(self):
        args = ("status", "--previous", str(FIXTURES / "gateway-measurements.json"),
                "--rolled-out-at", "2026-12-01T17:47:00Z", "--previous-hash-state", "rollback",
                "--window-start", "2026-12-01T17:00:00Z")
        for extra, message in (((), "provide both --window-start and --window-end"),
                               (("--window-end", "2026-12-01T16:00:00Z"), "must be later")):
            with self.subTest(extra=extra), redirect_stdout(io.StringIO()) as output, redirect_stderr(io.StringIO()) as error:
                self.assertEqual(gm.main([*args, *extra]), 1)
                self.assertEqual(output.getvalue(), "")
                self.assertIn(message, error.getvalue())


class KmsRootTests(unittest.TestCase):
    def test_k256_root_is_recovered_from_custody_chain_not_the_ca_key(self):
        measurements = gm.extract(REPORT, RELEASE)[0]
        self.assertEqual(measurements["kms"]["k256_public_key"], FIXTURE_K256_ROOT)
        self.assertNotEqual(measurements["kms"]["k256_public_key"], measurements["kms"]["ca_public_key"])
        self.assertEqual(gm.extract(REPORT, RELEASE)[0], EXPECTED)

    def test_recovery_id_offset_27_is_accepted(self):
        report = copy.deepcopy(REPORT)
        for entry in report["attestation"]["evidence"]["key_custody"]["keys"]:
            for index, signature in enumerate(entry["signature_chain"]):
                raw = bytearray.fromhex(signature)
                raw[64] += 27
                entry["signature_chain"][index] = raw.hex()
        self.assertEqual(gm.extract(report, RELEASE)[0], EXPECTED)

    def test_wrong_app_id_does_not_recover_the_root(self):
        evidence = REPORT["attestation"]["evidence"]
        app_id = bytes.fromhex(EXPECTED["app"]["app_id"])
        self.assertEqual(gm.kms_k256_root(evidence, app_id), FIXTURE_K256_ROOT)
        self.assertNotEqual(gm.kms_k256_root(evidence, bytes(20)), FIXTURE_K256_ROOT)

    def test_rejects_entries_that_recover_different_roots(self):
        report = copy.deepcopy(REPORT)
        entries = report["attestation"]["evidence"]["key_custody"]["keys"]
        app_id = bytes.fromhex(EXPECTED["app"]["app_id"])
        other_root = keys.PrivateKey(b"\x99" * 32)
        app_key = gm.recover_k256(
            f"{entries[1]['purpose']}:{entries[1]['kms_public_key']}".encode(), entries[1]["signature_chain"][0])
        entries[1]["signature_chain"][1] = other_root.sign_msg_hash(
            keccak(b"dstack-kms-issued:" + app_id + app_key)).to_bytes().hex()
        with self.assertRaisesRegex(ValueError, "different KMS roots"):
            gm.extract(report, RELEASE)

    def test_rejects_missing_or_malformed_custody(self):
        mutations = {
            "missing": lambda evidence: evidence.pop("key_custody"),
            "provider": lambda evidence: evidence["key_custody"].update(provider="other"),
            "no receipt": lambda evidence: evidence["key_custody"].update(keys=evidence["key_custody"]["keys"][1:]),
            "short chain": lambda evidence: evidence["key_custody"]["keys"][0]["signature_chain"].pop(),
            "bad recovery id": lambda evidence: evidence["key_custody"]["keys"][0]["signature_chain"].__setitem__(
                1, evidence["key_custody"]["keys"][0]["signature_chain"][1][:128] + "07"),
        }
        for name, mutate in mutations.items():
            report = copy.deepcopy(REPORT)
            mutate(report["attestation"]["evidence"])
            with self.subTest(name), self.assertRaises(ValueError):
                gm.extract(report, RELEASE)

    def test_cli_error_is_clean_without_custody(self):
        report = copy.deepcopy(REPORT)
        del report["attestation"]["evidence"]["key_custody"]
        with tempfile.TemporaryDirectory() as out:
            path = Path(out) / "no-custody.json"
            path.write_text(json.dumps(report))
            error = io.StringIO()
            with redirect_stderr(error):
                self.assertEqual(gm.main(["extract", "--attestation", str(path), "--release", RELEASE, "--out", out]), 1)
        self.assertIn("key custody", error.getvalue())

    def test_cli_error_is_clean_with_an_invalid_custody_signature(self):
        report = copy.deepcopy(REPORT)
        chain = report["attestation"]["evidence"]["key_custody"]["keys"][0]["signature_chain"]
        chain[0] = "00" * 32 + chain[0][64:]
        with tempfile.TemporaryDirectory() as out:
            path = Path(out) / "invalid-custody-signature.json"
            path.write_text(json.dumps(report))
            error = io.StringIO()
            with redirect_stderr(error):
                self.assertEqual(gm.main(["extract", "--attestation", str(path), "--release", RELEASE, "--out", out]), 1)
        self.assertIn("error: invalid KMS custody signature", error.getvalue())
        self.assertNotIn("Traceback", error.getvalue())

    def test_render_labels_both_kms_keys(self):
        rendered = gm.render(EXPECTED)
        self.assertIn(f"| kms.k256_public_key | `{FIXTURE_K256_ROOT}` |", rendered)
        self.assertIn(f"| kms.ca_public_key | `{EXPECTED['kms']['ca_public_key']}` |", rendered)
        self.assertNotIn("root_key", rendered)

    def test_schema_versions_do_not_mix_kms_fields(self):
        self.assertEqual(gm.validate(LEGACY), None)
        self.assertEqual(gm.validate(EXPECTED), None)
        legacy_with_new = copy.deepcopy(LEGACY)
        legacy_with_new["kms"]["k256_public_key"] = FIXTURE_K256_ROOT
        current_with_old = copy.deepcopy(EXPECTED)
        current_with_old["kms"]["root_key"] = current_with_old["kms"].pop("ca_public_key")
        for snapshot in (legacy_with_new, current_with_old):
            with self.assertRaisesRegex(ValueError, "invalid kms fields"):
                gm.validate(snapshot)
        for value in ("zz", "02" * 20, EXPECTED["kms"]["ca_public_key"]):
            bad = copy.deepcopy(EXPECTED)
            bad["kms"]["k256_public_key"] = value
            with self.assertRaises(ValueError):
                gm.validate(bad)

    def test_legacy_render_keeps_root_key_label(self):
        self.assertIn(f"| kms.root_key | `{LEGACY['kms']['root_key']}` |", gm.render(LEGACY))


class CheckTests(unittest.TestCase):
    def run_check(self, releases=None, assets=None, reports=None, *, paginated=False, served_spkis=None,
                  attestation_failures=None, summary=False):
        releases = releases if releases is not None else [release()]
        assets = assets if assets is not None else {RELEASE: EXPECTED}
        reports = reports if reports is not None else {}
        calls = []
        nonces = set()
        def peer_spki(response):
            hostname = response.url.split("/")[2]
            if served_spkis and hostname in served_spkis:
                return served_spkis[hostname]
            report = reports.get(hostname, REPORT)
            if not report:
                return EXPECTED["tls"][hostname]
            return next(key["spki_sha256"] for key in report["attestation"]["workload_keyset"]["tls_public_keys"]
                        if key["domain"] == hostname)
        def get(_session, url, **kwargs):
            calls.append(url)
            response = requests.Response()
            response.status_code = 200
            response.url = url
            if "api.github.com" in url:
                payload = releases if not paginated or "page=2" in url else []
                if paginated and "page=2" not in url:
                    response.headers["Link"] = '<https://api.github.com/repos/fixture/repo/releases?page=2>; rel="next"'
            elif url.startswith("https://fixture.invalid/"):
                payload = assets[url.rsplit("/", 1)[1][:-5]]
                self.assertNotIn("Authorization", kwargs.get("headers", {}))
            else:
                hostname = url.split("/")[2]
                payload = reports.get(hostname, REPORT)
                nonce = kwargs["params"]["nonce"]
                self.assertRegex(nonce, r"^[0-9a-f]{64}$")
                self.assertNotIn(nonce, nonces)
                nonces.add(nonce)
                failures = (attestation_failures or {}).get(hostname, [])
                if failures:
                    failure = failures.pop(0)
                    if isinstance(failure, Exception):
                        raise failure
                    response.status_code = failure
            response._content = json.dumps(payload).encode()
            response._content_consumed = True
            return response
        output, error = io.StringIO(), io.StringIO()
        with patch.object(requests.Session, "get", get), patch.object(gm, "peer_spki", peer_spki), redirect_stdout(output), redirect_stderr(error):
            args = ["check", "--repo", "fixture/repo"]
            result = gm.main(args + (["--summary"] if summary else []))
        return result, output.getvalue(), error.getvalue(), calls

    def test_match_checks_every_domain_and_paginates(self):
        result, output, error, calls = self.run_check(paginated=True)
        self.assertEqual((result, error), (0, ""))
        for hostname in EXPECTED["domains"]:
            self.assertIn(f"{hostname}: matches {RELEASE}", output)
            self.assertIn(f"https://{hostname}/v1/aci/attestation", calls)

    def test_checks_only_published_domains_from_both_channels(self):
        stable_domains = EXPECTED["domains"]
        rapid_domains = ["rapid.api.redpill.ai", "rapid.inference.phala.com"]
        stable_report = copy.deepcopy(REPORT)
        rapid_report = copy.deepcopy(REPORT)
        unpublished = {"domain": "unpublished.example.com", "spki_sha256": "ee" * 32}
        stable_report["attestation"]["workload_keyset"]["tls_public_keys"].append(unpublished)
        rapid_report["attestation"]["workload_keyset"]["tls_public_keys"] = [
            {"domain": rapid_domains[0], "spki_sha256": "aa" * 32},
            {"domain": rapid_domains[1], "spki_sha256": "bb" * 32},
            unpublished,
        ]
        stable = {**EXPECTED, "release": "gateway-stable-2026-11-04"}
        rapid, _, _ = gm.extract(rapid_report, "gateway-rapid-2026-11-04", domains=rapid_domains)
        result, output, error, calls = self.run_check(
            releases=[release(stable), release(rapid)],
            assets={snapshot["release"]: snapshot for snapshot in (stable, rapid)},
            reports={**dict.fromkeys(stable_domains, stable_report), **dict.fromkeys(rapid_domains, rapid_report)},
        )
        self.assertEqual((result, error), (0, ""))
        for snapshot in (stable, rapid):
            for hostname in snapshot["domains"]:
                self.assertIn(f"{hostname}: matches {snapshot['release']}", output)
        self.assertCountEqual([url for url in calls if url.endswith("/v1/aci/attestation")],
                              [f"https://{hostname}/v1/aci/attestation" for hostname in stable_domains + rapid_domains])

    def test_published_v1_asset_still_matches_live_v2_measurements(self):
        result, output, error, _ = self.run_check(assets={RELEASE: LEGACY})
        self.assertEqual((result, error), (0, ""))
        self.assertIn(f"tee.redpill.ai: matches {RELEASE}", output)

    def test_v1_asset_with_different_ca_key_is_drift(self):
        snapshot = copy.deepcopy(LEGACY)
        snapshot["kms"]["root_key"] = "aa" * 91
        result, _, error, _ = self.run_check(assets={RELEASE: snapshot})
        self.assertEqual(result, 1)
        self.assertIn("-    \"root_key\"", error)

    def test_v2_asset_with_different_k256_root_is_drift(self):
        snapshot = copy.deepcopy(EXPECTED)
        snapshot["kms"]["k256_public_key"] = OTHER_K256_ROOT
        result, _, error, _ = self.run_check(assets={RELEASE: snapshot})
        self.assertEqual(result, 1)
        self.assertIn(OTHER_K256_ROOT, error)
        self.assertIn(FIXTURE_K256_ROOT, error)

    def test_mismatch_reports_diff_and_continues_every_domain(self):
        snapshot = copy.deepcopy(EXPECTED)
        snapshot["tls"]["tee.redpill.ai"] = "ff" * 32
        result, _, error, calls = self.run_check(assets={RELEASE: snapshot})
        self.assertEqual(result, 1)
        self.assertIn("--- gateway-prod-2026-11-04", error)
        self.assertIn("+++ live/tee.redpill.ai", error)
        self.assertIn("ff" * 32, error)
        self.assertEqual(sum("/v1/aci/attestation" in url for url in calls), 3)

    def test_rollout_accepts_higher_prerelease_tag_announced_earlier(self):
        scheduled = copy.deepcopy(EXPECTED)
        scheduled["release"] = "gateway-prod-2026-11-06"
        scheduled["tls"]["tee.redpill.ai"] = "ee" * 32
        report = copy.deepcopy(REPORT)
        keys = report["attestation"]["workload_keyset"]["tls_public_keys"]
        next(key for key in keys if key["domain"] == "tee.redpill.ai")["spki_sha256"] = "ee" * 32
        result, output, error, _ = self.run_check(
            releases=[release(scheduled, prerelease=True, published_at="2026-11-04T00:00:00Z"), release()],
            assets={RELEASE: EXPECTED, scheduled["release"]: scheduled},
            reports={"tee.redpill.ai": report},
        )
        self.assertEqual((result, error), (0, ""))
        self.assertIn(f"api.redpill.ai: matches {RELEASE}", output)
        self.assertIn("tee.redpill.ai: matches gateway-prod-2026-11-06", output)

    def test_rollout_rejects_mixing_individual_fields_across_snapshots(self):
        published = copy.deepcopy(EXPECTED)
        published["tls"]["tee.redpill.ai"] = "ff" * 32
        scheduled = copy.deepcopy(EXPECTED)
        scheduled["release"] = "gateway-prod-2026-11-06"
        scheduled["tls"]["api.redpill.ai"] = "ee" * 32
        result, _, error, _ = self.run_check(
            releases=[release(published), release(scheduled, prerelease=True)],
            assets={RELEASE: published, scheduled["release"]: scheduled},
        )
        self.assertEqual(result, 1)
        self.assertIn("no accepted release matches", error)

    def test_higher_full_release_tag_wins_with_earlier_publication_time(self):
        for older_prefix, latest_prefix in (("prod", "stable"), ("stable", "prod")):
            with self.subTest(latest_prefix=latest_prefix):
                older_tag = f"gateway-{older_prefix}-2026-11-04"
                latest_tag = f"gateway-{latest_prefix}-2026-11-06"
                older = {**EXPECTED, "release": older_tag, "tls": {**EXPECTED["tls"], "tee.redpill.ai": "ee" * 32}}
                latest = {**EXPECTED, "release": latest_tag}
                result, output, error, calls = self.run_check(
                    releases=[release(older), release(latest, published_at="2026-11-04T00:00:00Z")],
                    assets={older_tag: older, latest_tag: latest},
                )
                self.assertEqual((result, error), (0, ""))
                self.assertIn(f"tee.redpill.ai: matches {latest_tag}", output)
                self.assertNotIn(f"https://fixture.invalid/{older_tag}.json", calls)

    def test_same_day_release_sequences_sort_numerically(self):
        suffixed = copy.deepcopy(EXPECTED)
        suffixed["release"] = f"{RELEASE}-10"
        older = copy.deepcopy(EXPECTED)
        older["release"] = "gateway-stable-2026-11-04-2"
        older["tls"]["tee.redpill.ai"] = "ee" * 32
        result, output, error, _ = self.run_check(
            releases=[release(older), release(suffixed)],
            assets={older["release"]: older, suffixed["release"]: suffixed},
        )
        self.assertEqual((result, error), (0, ""))
        self.assertIn(f"tee.redpill.ai: matches {RELEASE}-10", output)

    def test_full_stable_tag_supersedes_legacy_tag_with_same_date_and_sequence(self):
        legacy_tag = "gateway-prod-2026-12-02"
        stable_tag = "gateway-stable-2026-12-02"
        legacy = {**EXPECTED, "release": legacy_tag}
        stable = {**EXPECTED, "release": stable_tag}
        for prerelease in (False, True):
            with self.subTest(legacy_prerelease=prerelease):
                result, output, error, calls = self.run_check(
                    releases=[release(legacy, prerelease=prerelease), release(stable)],
                    assets={legacy_tag: legacy, stable_tag: stable},
                )
                self.assertEqual((result, error), (0, ""))
                self.assertIn(f"tee.redpill.ai: matches {stable_tag}", output)
                self.assertNotIn(f"https://fixture.invalid/{legacy_tag}.json", calls)

    def test_older_prerelease_tag_cannot_authorize_rollback_even_if_announced_later(self):
        published = copy.deepcopy(EXPECTED)
        published["tls"]["tee.redpill.ai"] = "ff" * 32
        old = copy.deepcopy(EXPECTED)
        old["release"] = "gateway-prod-2026-11-03"
        result, _, error, calls = self.run_check(
            releases=[release(old, prerelease=True, published_at="2026-11-06T00:00:00Z"), release(published)],
            assets={RELEASE: published, old["release"]: old},
        )
        self.assertEqual(result, 1)
        self.assertIn("no accepted release matches", error)
        self.assertNotIn(f"https://fixture.invalid/{old['release']}.json", calls)

    def test_served_tls_key_must_match_same_release_as_attestation(self):
        result, output, error, _ = self.run_check(served_spkis={"tee.redpill.ai": "ff" * 32})
        self.assertEqual(result, 1)
        self.assertIn("served TLS SPKI SHA-256=" + "ff" * 32, error)
        self.assertIn(EXPECTED["tls"]["tee.redpill.ai"], error)
        self.assertIn(f"api.redpill.ai: matches {RELEASE}", output)
        scheduled = copy.deepcopy(EXPECTED)
        scheduled["release"] = "gateway-prod-2026-11-06"
        scheduled["tls"]["tee.redpill.ai"] = "ff" * 32
        result, _, error, _ = self.run_check(
            releases=[release(), release(scheduled, prerelease=True)],
            assets={RELEASE: EXPECTED, scheduled["release"]: scheduled},
            served_spkis={"tee.redpill.ai": "ff" * 32},
        )
        self.assertEqual(result, 1)
        self.assertIn("tee.redpill.ai: no accepted release matches", error)

    def test_malformed_struct_fails_domain_cleanly_and_continues(self):
        report = copy.deepcopy(REPORT)
        event = next(event for event in report["attestation"]["evidence"]["event_log"] if event.get("event") == "compose-hash")
        event["event_type"] = -1
        result, output, error, _ = self.run_check(reports={"api.redpill.ai": report})
        self.assertEqual(result, 1)
        self.assertIn("api.redpill.ai:", error)
        self.assertNotIn("Traceback", error)
        self.assertIn("tee.redpill.ai: matches", output)

    def test_latest_selection_ignores_other_release_families_and_drafts(self):
        old = copy.deepcopy(EXPECTED)
        old["release"] = "gateway-prod-2026-11-03"
        draft = {**release(), "draft": True, "published_at": None, "assets": []}
        desktop = {**release(), "tag_name": "desktop-v9", "assets": []}
        result, _, error, _ = self.run_check(releases=[release(old, published_at="2026-11-04T00:00:00Z"),
                                                     draft, desktop, release()])
        self.assertEqual((result, error), (0, ""))

    def test_latest_full_release_and_newer_prereleases_are_selected_per_channel(self):
        stable = {**EXPECTED, "kms": {**EXPECTED["kms"], "k256_public_key": OTHER_K256_ROOT}}
        stable_next = {**EXPECTED, "release": "gateway-stable-2026-11-06"}
        rapid_hostname = "rapid.api.redpill.ai"
        rapid_report = copy.deepcopy(REPORT)
        keyset = rapid_report["attestation"]["workload_keyset"]
        keyset["tls_public_keys"] = [{**keyset["tls_public_keys"][0], "domain": rapid_hostname}]
        rapid, _, _ = gm.extract(rapid_report, "gateway-rapid-2026-11-10")
        rapid_next = {**rapid, "release": "gateway-rapid-2026-11-12"}
        rapid_old = {**rapid, "release": "gateway-rapid-2026-11-09"}
        assets = {snapshot["release"]: snapshot for snapshot in (stable, stable_next, rapid, rapid_next)}
        result, output, error, calls = self.run_check(
            releases=[release(rapid_next, prerelease=True), release(rapid), release(rapid_old, prerelease=True),
                      release(stable_next, prerelease=True), release(stable)],
            assets=assets, reports={rapid_hostname: rapid_report},
        )
        self.assertEqual((result, error), (0, ""))
        self.assertIn(f"tee.redpill.ai: matches {stable_next['release']}", output)
        self.assertIn(f"{rapid_hostname}: matches {rapid['release']}", output)
        self.assertCountEqual([url for url in calls if url.startswith("https://fixture.invalid/")],
                              [f"https://fixture.invalid/{tag}.json" for tag in assets])

    def test_channel_without_a_full_release_does_not_contribute_prereleases(self):
        rapid = {**EXPECTED, "release": "gateway-rapid-2026-11-06"}
        prerelease = release(prerelease=True)
        result, output, error, calls = self.run_check(
            releases=[prerelease, release(rapid)], assets={rapid["release"]: rapid},
        )
        self.assertEqual((result, error), (0, ""))
        self.assertIn(f"tee.redpill.ai: matches {rapid['release']}", output)
        self.assertNotIn(f"https://fixture.invalid/{RELEASE}.json", calls)

        result, _, error, calls = self.run_check(releases=[prerelease, release(rapid, prerelease=True)])
        self.assertEqual(result, 1)
        self.assertIn("no published gateway release found in either channel", error)
        self.assertEqual(len(calls), 1)

    def test_hostname_in_both_channels_fails_before_live_requests(self):
        rapid = {**EXPECTED, "release": "gateway-rapid-2026-11-06"}
        result, _, error, calls = self.run_check(
            releases=[release(), release(rapid)], assets={RELEASE: EXPECTED, rapid["release"]: rapid}, summary=True,
        )
        self.assertEqual(result, 1)
        self.assertIn("api.redpill.ai appears in both Stable and Rapid release measurements", error)
        self.assertFalse(any("/v1/aci/attestation" in url for url in calls))

    def test_missing_release_asset_is_clear_error_before_live_requests(self):
        result, _, error, calls = self.run_check(releases=[{**release(), "assets": []}])
        self.assertEqual(result, 1)
        self.assertIn(f"{RELEASE}: missing or duplicate measurements.json", error)
        self.assertEqual(len(calls), 1)

    def test_prerelease_missing_asset_and_wrong_asset_tag_fail_closed(self):
        scheduled = copy.deepcopy(EXPECTED)
        scheduled["release"] = "gateway-prod-2026-11-06"
        result, _, error, _ = self.run_check(
            releases=[release(), {**release(scheduled, prerelease=True), "assets": []}],
        )
        self.assertEqual(result, 1)
        self.assertIn("gateway-prod-2026-11-06: missing or duplicate measurements.json", error)
        result, _, error, _ = self.run_check(assets={RELEASE: scheduled})
        self.assertEqual(result, 1)
        self.assertIn("asset release != release tag", error)

    def test_network_errors_return_nonzero_without_traceback(self):
        error = io.StringIO()
        with patch.object(requests.Session, "get", side_effect=requests.Timeout("fixture timeout")), redirect_stderr(error):
            self.assertEqual(gm.main(["check"]), 1)
        self.assertIn("error: fixture timeout", error.getvalue())
        self.assertNotIn("Traceback", error.getvalue())

    def test_unavailable_live_domain_does_not_skip_other_domains(self):
        result, output, error, _ = self.run_check(reports={"api.redpill.ai": {}})
        self.assertEqual(result, 1)
        self.assertIn("api.redpill.ai:", error)
        self.assertIn("tee.redpill.ai: matches", output)

    def test_brief_domain_outage_recovers_within_three_attempts(self):
        with patch.object(gm.time, "sleep") as sleep:
            result, output, error, calls = self.run_check(
                attestation_failures={"api.redpill.ai": [requests.Timeout(), 503]}, summary=True,
            )
        self.assertEqual((result, error), (0, ""))
        self.assertIn(f"api.redpill.ai: matches {RELEASE}", output)
        self.assertEqual(calls.count("https://api.redpill.ai/v1/aci/attestation"), 3)
        self.assertEqual([call.args for call in sleep.call_args_list], [(5,), (15,)])

    def test_persistent_domain_outage_fails_at_threshold_with_safe_summary(self):
        with patch.object(gm.time, "sleep") as sleep:
            result, output, error, calls = self.run_check(
                attestation_failures={"api.redpill.ai": [requests.ConnectionError("private detail")] * 3},
                summary=True,
            )
        self.assertEqual(result, 1)
        self.assertEqual(error, "api.redpill.ai: attestation unavailable after 3 attempts\n")
        self.assertIn(f"tee.redpill.ai: matches {RELEASE}", output)
        self.assertEqual(calls.count("https://api.redpill.ai/v1/aci/attestation"), 3)
        self.assertEqual(sleep.call_count, 2)

    def test_tls_errors_and_measurement_mismatches_fail_without_retry_or_raw_summary(self):
        with patch.object(gm.time, "sleep") as sleep:
            result, _, error, calls = self.run_check(
                attestation_failures={"api.redpill.ai": [requests.exceptions.SSLError("private detail")]},
                served_spkis={"tee.redpill.ai": "ff" * 32},
                summary=True,
            )
        self.assertEqual(result, 1)
        self.assertEqual(error, "api.redpill.ai: cannot validate attestation\n"
                                "tee.redpill.ai: no accepted release matches\n")
        self.assertEqual(sum("/v1/aci/attestation" in url for url in calls), 3)
        sleep.assert_not_called()


if __name__ == "__main__":
    unittest.main()
