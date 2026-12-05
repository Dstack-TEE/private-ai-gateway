#!/usr/bin/env python3
"""Record gateway releases in the public Sigstore log and link the record from their notes.

Run by .github/workflows/gateway-release-attestation.yml, which signs with
actions/attest. Needs `gh` and `openssl` on PATH and GH_REPO set.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from urllib.parse import quote

RELEASE_PATTERN = re.compile(r"gateway-(stable|rapid)-[0-9]{4}-[0-9]{2}-[0-9]{2}(?:-[1-9][0-9]*)?")
ASSETS = ("measurements.json", "app_compose.json", "docker-compose.yml")
PREDICATE_TYPE = "https://in-toto.io/attestation/release/v0.2"
WORKFLOW = ".github/workflows/gateway-release-attestation.yml"
SIGNER_REF = "refs/heads/main"
# Newest releases first; a gateway release stays in this window for weeks.
SCAN_LIMIT = 50
START = "<!-- sigstore-attestation -->"
END = "<!-- /sigstore-attestation -->"
SECTION = re.compile(re.escape(START) + ".*?" + re.escape(END), re.S)
EXTRA_SECTION = re.compile(r"\s*" + SECTION.pattern, re.S)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def repo():
    return os.environ["GH_REPO"]


def signer_workflow():
    """The --signer-workflow value; the certificate SAN is this under https://github.com/."""
    return f"{repo()}/{WORKFLOW}@{SIGNER_REF}"


def gh(*args):
    return subprocess.run(["gh", *args], check=True, stdout=subprocess.PIPE, text=True).stdout


def get_release(tag):
    require(RELEASE_PATTERN.fullmatch(tag), f"{tag!r} is not a gateway-stable-* or gateway-rapid-* tag")
    release = json.loads(gh("api", f"repos/{repo()}/releases/tags/{tag}"))
    require(not release["draft"], f"{tag} is a draft")
    require(release["immutable"], f"{tag} is not an immutable release")
    return release


def listed_digests(release):
    digests = {asset["name"]: asset.get("digest") or "" for asset in release["assets"] if asset["name"] in ASSETS}
    for name in ASSETS:
        require(digests.get(name, "").startswith("sha256:"), f"{release['tag_name']}: no {name} asset with a SHA-256 digest")
    return {name: digests[name].removeprefix("sha256:") for name in ASSETS}


def attestations(digest):
    path = (f"repos/{repo()}/attestations/sha256:{digest}"
            f"?per_page=100&predicate_type={quote(PREDICATE_TYPE, safe='')}")
    result = subprocess.run(["gh", "api", "--paginate", "--slurp", path], capture_output=True, text=True)
    if result.returncode != 0:
        if "(HTTP 404)" in result.stderr:  # the API answers 404 when there are none
            return []
        sys.stderr.write(result.stderr)
        result.check_returncode()
    return [attestation for page in json.loads(result.stdout) for attestation in page["attestations"]]


def certificate_uris(bundle):
    raw = bundle.get("verificationMaterial", {}).get("certificate", {}).get("rawBytes")
    if not raw:
        return []
    out = subprocess.run(["openssl", "x509", "-inform", "DER", "-noout", "-ext", "subjectAltName"],
                         input=base64.b64decode(raw), check=True, capture_output=True).stdout.decode()
    return [part.strip()[4:] for line in out.splitlines()[1:] for part in line.split(",")
            if part.strip().startswith("URI:")]


def purl(tag):
    return f"pkg:github/{repo()}@{tag}"


def log_index(bundle):
    entries = bundle.get("verificationMaterial", {}).get("tlogEntries") or []
    require(entries, "the attestation has no public Rekor entry")
    return int(entries[0]["logIndex"])


def find_record(tag, digests):
    """Return (Rekor log index, bundle) of this workflow's attestation for the release, or None.

    measurements.json names its release, so its digest finds only this release's records.
    The earliest entry is the release's record.
    """
    signer = f"https://github.com/{signer_workflow()}"
    records = []
    for attestation in attestations(digests["measurements.json"]):
        bundle = attestation.get("bundle")
        require(bundle, f"{tag}: the attestations API returned an attestation without its bundle")
        if signer not in certificate_uris(bundle):
            continue
        statement = json.loads(base64.b64decode(bundle["dsseEnvelope"]["payload"]))
        if statement.get("predicateType") != PREDICATE_TYPE:
            continue
        subjects = sorted((subject["name"], subject["digest"]["sha256"]) for subject in statement["subject"])
        require(statement["predicate"].get("purl") == purl(tag) and subjects == sorted(digests.items()),
                f"{tag}: an attestation from this workflow covers different files")
        records.append((log_index(bundle), bundle))
    return min(records, key=lambda record: record[0], default=None)


def render_section(index, digests):
    rows = "\n".join(f"| `{name}` | [`{digest}`](https://search.sigstore.dev/?hash={digest}) |"
                     for name, digest in digests.items())
    return f"""{START}
### Sigstore record

A record that this release published the files below is in the public Sigstore log: [Rekor entry {index}](https://search.sigstore.dev/?logIndex={index}), signed by this repository's [release attestation workflow](https://github.com/{repo()}/blob/main/{WORKFLOW}) on `main`. It shows what this release published, not what a deployment is running.

| File | SHA-256 |
| --- | --- |
{rows}

A digest search lists entries from any signer; check that the signer is this workflow. To verify a downloaded file:

```sh
gh attestation verify measurements.json --repo {repo()} \\
  --predicate-type {PREDICATE_TYPE} \\
  --signer-workflow {signer_workflow()}
```
{END}"""


def with_section(body, section):
    """Return the body with exactly one section: replaced in place, or appended."""
    blocks = list(SECTION.finditer(body))
    if not blocks:
        return (body.rstrip() + "\n\n" if body.strip() else "") + section + "\n"
    first = blocks[0]
    return body[:first.start()] + section + EXTRA_SECTION.sub("", body[first.end():])


def plan(tag):
    """List the releases that need signing or a notes update.

    A release is left out only when its record exists and its notes link it. Anything
    else, including a release that fails a check here, goes to the publish job, which
    checks the downloaded files and fails loudly for that release alone.
    """
    if tag:
        releases = [get_release(tag)]
    else:
        releases = []
        for release in json.loads(gh("api", f"repos/{repo()}/releases?per_page={SCAN_LIMIT}")):
            if release["draft"] or not RELEASE_PATTERN.fullmatch(release["tag_name"]):
                continue
            if not release["immutable"]:
                print(f"::notice::{release['tag_name']}: skipped; not an immutable release")
                continue
            releases.append(release)
    pending = []
    for release in releases:
        tag = release["tag_name"]
        try:
            digests = listed_digests(release)
            record = find_record(tag, digests)
        except ValueError as error:
            print(f"::warning::{tag}: {error}")
            pending.append(tag)
            continue
        if record is None:
            print(f"{tag}: to be signed")
            pending.append(tag)
        elif with_section(release["body"] or "", render_section(record[0], digests)) != (release["body"] or ""):
            print(f"{tag}: Rekor entry {record[0]}; notes to be updated")
            pending.append(tag)
        else:
            print(f"{tag}: Rekor entry {record[0]}; notes up to date")
    return pending


def download(tag, assets):
    require(not assets.exists(), f"{assets} already exists")
    assets.mkdir(parents=True)
    patterns = [arg for name in ASSETS for arg in ("--pattern", name)]
    gh("release", "download", tag, "--dir", str(assets), *patterns)
    missing = [name for name in ASSETS if not (assets / name).is_file()]
    require(not missing, f"{tag}: missing {', '.join(missing)}")
    for name in ASSETS:
        gh("release", "verify-asset", tag, str(assets / name))
    return {name: hashlib.sha256((assets / name).read_bytes()).hexdigest() for name in ASSETS}


def prepare(tag, assets, predicate_path):
    """Download and check the files; return the existing record's log index, or None."""
    release = get_release(tag)
    digests = download(tag, assets)
    require(digests == listed_digests(release), f"{tag}: downloaded files differ from the listed digests")
    record = find_record(tag, digests)
    if record is not None:
        index, bundle = record
        with tempfile.NamedTemporaryFile("w", suffix=".json") as file:
            json.dump(bundle, file)
            file.flush()
            gh("attestation", "verify", str(assets / "measurements.json"), "--bundle", file.name,
               "--repo", repo(), "--predicate-type", PREDICATE_TYPE, "--signer-workflow", signer_workflow())
        return index
    predicate = {"purl": purl(tag), "packageId": os.environ["GITHUB_REPOSITORY_ID"],
                 "repository": repo(), "tag": tag}
    predicate_path.write_text(json.dumps(predicate, indent=2) + "\n")
    return None


def update_notes(tag, assets, index):
    digests = {name: hashlib.sha256((assets / name).read_bytes()).hexdigest() for name in ASSETS}
    body = get_release(tag)["body"] or ""
    updated = with_section(body, render_section(index, digests))
    if updated == body:
        print(f"{tag}: notes already link Rekor entry {index}")
        return
    with tempfile.NamedTemporaryFile("w", suffix=".md") as file:
        file.write(updated)
        file.flush()
        # releases/latest must stay on desktop-v*; installers resolve it.
        gh("release", "edit", tag, "--notes-file", file.name, "--latest=false")
    print(f"{tag}: notes link Rekor entry {index}")


def set_output(name, value):
    path = os.environ.get("GITHUB_OUTPUT")
    if path:
        with open(path, "a") as file:
            file.write(f"{name}={value}\n")
    print(f"{name}={value}")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    plan_parser = commands.add_parser("plan", help="list releases that need work (output: tags)")
    plan_parser.add_argument("--tag", default="", help="check only this release")
    prepare_parser = commands.add_parser("prepare", help="download and check a release (output: log-index)")
    prepare_parser.add_argument("tag")
    prepare_parser.add_argument("--assets", type=Path, required=True, help="new directory for the files")
    prepare_parser.add_argument("--predicate", type=Path, required=True, help="where to write the predicate")
    notes_parser = commands.add_parser("notes", help="add or refresh the Sigstore section")
    notes_parser.add_argument("tag")
    notes_parser.add_argument("--assets", type=Path, required=True)
    notes_parser.add_argument("--log-index", default="", help="existing record's Rekor log index")
    notes_parser.add_argument("--bundle", default="", help="bundle from a new attestation")
    args = parser.parse_args(argv)
    try:
        if args.command == "plan":
            set_output("tags", json.dumps(plan(args.tag)))
        elif args.command == "prepare":
            index = prepare(args.tag, args.assets, args.predicate)
            set_output("log-index", "" if index is None else index)
        else:
            require(bool(args.log_index) != bool(args.bundle), "pass exactly one of --log-index and --bundle")
            index = int(args.log_index) if args.log_index else log_index(json.loads(Path(args.bundle).read_text()))
            update_notes(args.tag, args.assets, index)
    except ValueError as error:
        print(f"::error::{error}")
        return 1
    except subprocess.CalledProcessError as error:
        print(f"::error::{' '.join(error.cmd)} exited with status {error.returncode}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
