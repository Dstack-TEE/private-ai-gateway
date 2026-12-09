#!/usr/bin/env python3
"""Extract release measurements, render release notes, and check live drift.

This is a measurement consistency tool, not a cryptographic quote verifier.
Run with the repository's locked uv environment (requests, PyYAML, cryptography).
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import difflib
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import struct
import sys
import time
from urllib.parse import urlsplit
from zoneinfo import ZoneInfo

import requests
import yaml
from cryptography import x509
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from eth_keys import keys as secp256k1
from eth_keys.exceptions import BadSignature
from eth_utils import ValidationError, keccak

SCHEMA = "gateway-measurements/v2"
LEGACY_SCHEMA = "gateway-measurements/v1"
DEFAULT_REPO = "Dstack-TEE/private-ai-gateway"
STABLE_NOTE_DOMAINS = ("api.redpill.ai", "tee.redpill.ai", "inference.phala.com")
RELEASE_PATTERN = re.compile(r"gateway-(stable|rapid|prod)-([0-9]{4}-[0-9]{2}-[0-9]{2})(?:-([1-9][0-9]*))?")
CHECK_RETRY_DELAYS = (5, 15)
FIELDS_BY_SCHEMA = {
    SCHEMA: {
        "app": ("compose_hash", "app_id", "repo_url", "repo_commit", "launcher_image"),
        "kms": ("ca_public_key", "k256_public_key"),
        "os": ("image", "image_hash", "mrtd", "rtmr0", "rtmr1", "rtmr2", "vcpus", "memory_bytes"),
    },
    # Published before the k256 root was recorded. `root_key` is the KMS CA public key.
    LEGACY_SCHEMA: {
        "app": ("compose_hash", "app_id", "repo_url", "repo_commit", "launcher_image"),
        "kms": ("root_key",),
        "os": ("image", "image_hash", "mrtd", "rtmr0", "rtmr1", "rtmr2", "vcpus", "memory_bytes"),
    },
}
FIELDS = FIELDS_BY_SCHEMA[SCHEMA]
CUSTODY_PURPOSE = "aci.receipt.ed25519.v1"
DSTACK_RUNTIME_EVENT_TYPE = 0x08000001
# Published on-chain KMS root CA public keys (DER SPKI hex, cloud.phala.com/reference-values)
# -> (name, chain id, public RPC) of the chain that holds their app contracts.
BASE_KMS_CA = (
    "3059301306072a8648ce3d020106082a8648ce3d030107034200048bf84f52911056474c207cb50b4e8010"
    "d984f8975ea57b8f0c8b17502181c283e93a68a9864ad19f629508cc699f125be3871ec2e26ab0597e5bca4e29b7425f"
)
ETHEREUM_KMS_CA = (
    "3059301306072a8648ce3d020106082a8648ce3d03010703420004daad2c8833eae6d5912fdc9b1d088caa"
    "771120fab387a019acced35f40951561a97621078a66008aaa15c51420086960be14b24dc326b5c012038fdd68812710"
)
FAST_ETHEREUM_KMS_CA = (
    "3059301306072a8648ce3d020106082a8648ce3d03010703420004ea1c6e8bc884ba04d64ca8ffe6ceb7d9"
    "e23d8e85fb261f31e31dd60bde7a28181ce327c6989d3263a2ca9abbe81dfa218dd7027df22eab479176396b0f4c637e"
)
ETHEREUM_CHAIN = ("Ethereum", 1, "https://ethereum-rpc.publicnode.com")
KMS_APP_CHAINS = {
    BASE_KMS_CA: ("Base", 8453, "https://mainnet.base.org"),
    ETHEREUM_KMS_CA: ETHEREUM_CHAIN,
    FAST_ETHEREUM_KMS_CA: ETHEREUM_CHAIN,
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def hex_bytes(value, size=None):
    require(isinstance(value, str) and re.fullmatch(r"[0-9a-fA-F]+", value), "expected hexadecimal string")
    result = bytes.fromhex(value)
    require(size is None or len(result) == size, f"expected {size} hex bytes")
    return result


def text(value):
    require(isinstance(value, str) and bool(value.strip()), "expected nonempty string")
    return value


def domain(value):
    text(value)
    require(len(value) <= 253 and all(
        re.fullmatch(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?", label)
        for label in value.split(".")
    ), f"invalid domain: {value!r}")
    return value


def json_text(value):
    return json.dumps(value, indent=2, ensure_ascii=False) + "\n"


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


class ResolveAdapter(requests.adapters.HTTPAdapter):
    """Use Requests' pool-key hook to change the address while retaining TLS SNI."""

    def __init__(self, hostname, address):
        self.hostname = hostname
        self.address = address
        super().__init__()

    def build_connection_pool_key_attributes(self, request, verify, cert=None):
        host, pool = super().build_connection_pool_key_attributes(request, verify, cert)
        require(host["host"] == self.hostname, "resolve host does not match URL")
        host["host"] = self.address
        pool.update(server_hostname=self.hostname, assert_hostname=self.hostname)
        return host, pool

    def add_headers(self, request, **kwargs):
        super().add_headers(request, **kwargs)
        request.headers["Host"] = urlsplit(request.url).netloc


class AttestationUnavailable(ValueError):
    """An attestation request failed with a retryable HTTP status."""


def peer_spki(response):
    # Read before consuming the streamed response, which releases its connection.
    connection = getattr(response.raw, "connection", None)
    sock = getattr(connection, "sock", None)
    require(sock is not None, "TLS peer certificate unavailable on attestation connection")
    certificate = x509.load_der_x509_certificate(sock.getpeercert(binary_form=True))
    spki = certificate.public_key().public_bytes(Encoding.DER, PublicFormat.SubjectPublicKeyInfo)
    return hashlib.sha256(spki).hexdigest()


def fetch_attestation(url, resolve=None):
    parsed = urlsplit(url)
    require(parsed.scheme == "https" and parsed.hostname and not parsed.username
            and not parsed.password and not parsed.query and not parsed.fragment
            and parsed.path in ("", "/", "/v1", "/v1/"), "expected HTTPS gateway base URL")
    with requests.Session() as session:
        if resolve:
            hostname, separator, address = resolve.partition(":")
            require(separator and hostname == parsed.hostname, "--resolve must be URL-host:ip")
            ipaddress.ip_address(address)
            # An explicit address must bypass environment proxies; TLS remains verified.
            session.trust_env = False
            session.mount("https://", ResolveAdapter(hostname, address))
        with session.get(
            f"https://{parsed.netloc}/v1/aci/attestation",
            params={"nonce": secrets.token_hex(32)}, timeout=(10, 60), allow_redirects=False,
            stream=True,
        ) as response:
            if response.status_code in (408, 429) or 500 <= response.status_code < 600:
                raise AttestationUnavailable(f"{parsed.hostname}: attestation HTTP {response.status_code}")
            require(response.status_code == 200, f"{parsed.hostname}: attestation HTTP {response.status_code}")
            served_spki = peer_spki(response)
            return response.json(), served_spki


def fetch_attestation_for_check(url):
    for delay in (*CHECK_RETRY_DELAYS, None):
        try:
            return fetch_attestation(url)
        except requests.exceptions.SSLError:
            raise
        except (AttestationUnavailable, requests.ConnectionError, requests.Timeout,
                requests.exceptions.ChunkedEncodingError) as exc:
            if delay is None:
                raise AttestationUnavailable(str(exc)) from exc
            time.sleep(delay)


def compressed_k256(value):
    raw = hex_bytes(value)
    try:
        if len(raw) == 65 and raw[0] == 4:
            return secp256k1.PublicKey(raw[1:]).to_compressed_bytes().hex()
        require(len(raw) == 33, "expected a secp256k1 public key")
        return secp256k1.PublicKey.from_compressed_bytes(raw).to_compressed_bytes().hex()
    except ValidationError as exc:
        raise ValueError("invalid KMS custody public key") from exc


def recover_k256(message, signature):
    """Recover the compressed secp256k1 public key that signed keccak256(message)."""
    raw = hex_bytes(signature, 65)
    recovery = raw[64] - 27 if 27 <= raw[64] <= 30 else raw[64]
    require(recovery in (0, 1), "invalid signature recovery id")
    try:
        sig = secp256k1.Signature(vrs=(recovery, int.from_bytes(raw[:32], "big"),
                                     int.from_bytes(raw[32:64], "big")))
        return sig.recover_public_key_from_msg_hash(keccak(message)).to_compressed_bytes()
    except (BadSignature, ValidationError) as exc:
        raise ValueError("invalid KMS custody signature") from exc


def kms_k256_root(evidence, app_id):
    """Recover the dstack KMS secp256k1 root public key from the key-custody chains.

    Each chain is two signatures: the app key signs `purpose:kms_public_key`, and the
    KMS root signs `dstack-kms-issued:` + app_id + app key. The root is recovered from
    every custody entry and all of them must agree, so the value does not rest on one
    signature. This does not check that the receipt key belongs to the attested
    keyset; `pap verify` does that.
    """
    custody = evidence.get("key_custody")
    require(isinstance(custody, dict) and custody.get("provider") == "dstack-kms",
            "report has no dstack-kms key custody")
    entries = custody["keys"]
    require(isinstance(entries, list) and entries, "key custody has no keys")
    roots = set()
    for entry in entries:
        require(isinstance(entry, dict), "key custody entry must be an object")
        chain = entry["signature_chain"]
        require(isinstance(chain, list) and len(chain) == 2, "expected a two-signature KMS chain")
        message = f"{text(entry['purpose'])}:{compressed_k256(entry['kms_public_key'])}".encode()
        app_key = recover_k256(message, chain[0])
        roots.add(recover_k256(b"dstack-kms-issued:" + app_id + app_key, chain[1]).hex())
    require(any(entry.get("role") == "receipt" and entry.get("purpose") == CUSTODY_PURPOSE
                for entry in entries), "key custody has no receipt key")
    require(len(roots) == 1, "key custody chains recover different KMS roots")
    return roots.pop()


def measured_evidence(report):
    require(isinstance(report, dict), "attestation report must be an object")
    attestation = report["attestation"]
    require(isinstance(attestation, dict), "attestation must be an object")
    evidence = attestation["evidence"]
    require(isinstance(evidence, dict), "evidence must be an object")
    quote = hex_bytes(evidence["quote"])
    require(len(quote) >= 48 + 584 and struct.unpack_from("<H", quote)[0] == 4
            and struct.unpack_from("<I", quote, 4)[0] == 0x81, "expected TDX v4 quote")
    body = quote[48:]
    events = evidence["event_log"]
    if isinstance(events, str):
        events = json.loads(events)
    require(isinstance(events, list), "event_log must be a JSON list")
    registers = [bytes(48) for _ in range(4)]
    boot = {}
    ready = False
    for event in events:
        require(isinstance(event, dict), "event must be an object")
        imr = event["imr"]
        require(type(imr) is int and 0 <= imr < 4, "invalid event IMR")
        if imr != 3:
            digest = hex_bytes(event["digest"], 48)
            registers[imr] = hashlib.sha384(registers[imr] + digest).digest()
            continue

        event_type = event["event_type"]
        require(type(event_type) is int and event_type == DSTACK_RUNTIME_EVENT_TYPE,
                "RTMR3 event is not a dstack runtime event")
        name = event["event"]
        require(isinstance(name, str), "runtime event name must be a string")
        payload_hex = event["event_payload"]
        payload = b"" if payload_hex == "" else hex_bytes(payload_hex)
        version = event.get("version", 1)
        require(type(version) is int and version in (1, 2), "unknown dstack event log version")
        if version == 1:
            require(":" not in name, "V1 runtime event name must not contain ':'")
            preimage = struct.pack("<I", event_type) + b":" + name.encode() + b":" + payload
        else:
            # The fixed ASCII keys, strings and event type serialize as canonical JSON.
            preimage = json.dumps({"name": name, "payload": payload.hex(), "type": event_type},
                                  sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()
        digest = hashlib.sha384(preimage).digest()
        supplied_digest = event.get("digest", "")
        if supplied_digest != "":
            require(hex_bytes(supplied_digest, 48) == digest, f"event payload digest mismatch: {name}")
        registers[imr] = hashlib.sha384(registers[imr] + digest).digest()

        if ready:
            continue
        if name == "system-ready":
            ready = True
        if name in ("app-id", "compose-hash", "os-image-hash", "key-provider", "system-ready"):
            require(name not in boot, f"duplicate boot event: {name}")
            boot[name] = payload
    for i, register in enumerate(registers):
        require(register == body[328 + i * 48:376 + i * 48], f"event log RTMR{i} != quote RTMR{i}")
    require(ready, "event log has no system-ready event")
    require({"app-id", "compose-hash", "os-image-hash", "key-provider"} <= boot.keys(),
            "event log is missing a required boot measurement")
    app_compose = text(evidence["app_compose"])
    compose_hash = hashlib.sha256(app_compose.encode()).digest()
    require(compose_hash == boot["compose-hash"], "sha256(app_compose) != measured compose-hash")
    vm = evidence["vm_config"]
    if isinstance(vm, str):
        vm = json.loads(vm)
    require(isinstance(vm, dict), "vm_config must be an object")
    require(hex_bytes(vm["os_image_hash"], 32) == boot["os-image-hash"], "VM OS image hash != measured OS image hash")
    key_provider = json.loads(boot["key-provider"])
    require(isinstance(key_provider, dict), "key-provider payload must be an object")
    require(key_provider["name"] == "kms", "expected KMS key provider")
    return attestation, app_compose, {
        "compose_hash": compose_hash.hex(),
        "app_id": boot["app-id"].hex(),
        "ca_public_key": text(key_provider["id"]),
        "k256_public_key": kms_k256_root(evidence, boot["app-id"]),
        "os": {
            "image": vm["image"], "image_hash": vm["os_image_hash"],
            "mrtd": body[136:184].hex(),
            **{f"rtmr{i}": registers[i].hex() for i in range(3)},
            "vcpus": vm["cpu_count"], "memory_bytes": vm["memory_size"],
        },
    }


def compose_identity(compose):
    document = yaml.safe_load(compose)
    require(isinstance(document, dict) and isinstance(document.get("services"), dict),
            "Compose must contain a services object")
    require(all(isinstance(service, dict) for service in document["services"].values()),
            "Compose services must be objects")
    launchers = [service for service in document["services"].values()
                 if "private-ai-launcher@sha256:" in str(service.get("image", ""))]
    require(len(launchers) == 1, "expected one private-ai-launcher service pinned by digest")
    launcher = launchers[0]
    environment = launcher["environment"]
    if isinstance(environment, list):
        require(all(isinstance(item, str) and "=" in item for item in environment),
                "launcher environment must contain literal KEY=value entries")
        environment = dict(item.split("=", 1) for item in environment)
    require(isinstance(environment, dict), "launcher environment must be a list or object")
    return {
        "repo_url": environment["PRIVATE_AI_GATEWAY_REPO_URL"],
        "repo_commit": environment["PRIVATE_AI_GATEWAY_REPO_COMMIT"],
        "launcher_image": launcher["image"],
    }


def extract(report, release, compose=None, *, domains=None):
    attestation, app_compose, measured = measured_evidence(report)
    app = json.loads(app_compose)
    require(isinstance(app, dict), "app_compose must be an object")
    identity = compose_identity(app["docker_compose_file"])
    provenance = attestation["source_provenance"]
    require(isinstance(provenance, dict), "source_provenance must be an object")
    require(all(identity[key] == provenance[key] for key in ("repo_url", "repo_commit")),
            "source_provenance != measured launcher source pin")
    if compose is not None:
        app["docker_compose_file"] = compose
        app_compose = json.dumps(app, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
        measured["compose_hash"] = hashlib.sha256(app_compose.encode()).hexdigest()
        identity = compose_identity(compose)
    tls = {}
    keyset = attestation["workload_keyset"]
    require(isinstance(keyset, dict) and isinstance(keyset.get("tls_public_keys"), list),
            "workload_keyset must contain a tls_public_keys list")
    for entry in keyset["tls_public_keys"]:
        require(isinstance(entry, dict), "TLS entry must be an object")
        hostname = domain(entry["domain"])
        require(hostname not in tls, f"duplicate TLS domain: {hostname}")
        tls[hostname] = hex_bytes(entry["spki_sha256"], 32).hex()
    if domains is not None:
        for hostname in domains:
            require(domain(hostname) in tls, f"domain absent from attested TLS keyset: {hostname}")
    domains = sorted(tls if domains is None else domains)
    measurements = {
        "schema": SCHEMA, "release": release, "domains": domains,
        "app": {"compose_hash": measured["compose_hash"], "app_id": measured["app_id"], **identity},
        "kms": {"ca_public_key": measured["ca_public_key"],
                "k256_public_key": measured["k256_public_key"]}, "os": measured["os"],
        "tls": {hostname: tls[hostname] for hostname in domains},
    }
    validate(measurements)
    return measurements, app_compose, app["docker_compose_file"]


def validate(measurements):
    require(isinstance(measurements, dict), "measurements must be an object")
    require(set(measurements) == {"schema", "release", "domains", "app", "kms", "os", "tls"},
            "invalid measurements fields")
    schema = measurements["schema"]
    require(schema in FIELDS_BY_SCHEMA, f"expected schema {SCHEMA} or {LEGACY_SCHEMA}")
    fields_by_group = FIELDS_BY_SCHEMA[schema]
    require(RELEASE_PATTERN.fullmatch(text(measurements["release"])), "invalid gateway release tag")
    domains = measurements["domains"]
    require(isinstance(domains, list) and domains and len(set(domains)) == len(domains), "expected unique domains")
    for hostname in domains:
        domain(hostname)
    require(isinstance(measurements["tls"], dict) and set(measurements["tls"]) == set(domains), "TLS domains != domains")
    for value in measurements["tls"].values():
        hex_bytes(value, 32)
    for group, fields in fields_by_group.items():
        require(isinstance(measurements[group], dict) and set(measurements[group]) == set(fields), f"invalid {group} fields")
        for field in fields:
            value = measurements[group][field]
            if field in ("vcpus", "memory_bytes"):
                require(type(value) is int and value > 0, f"expected positive integer: {field}")
            else:
                text(value)
    for group, field, size in (("app", "compose_hash", 32), ("app", "app_id", 20),
                               ("os", "image_hash", 32), ("os", "mrtd", 48),
                               *(("os", f"rtmr{i}", 48) for i in range(3))):
        hex_bytes(measurements[group][field], size)
    for field in fields_by_group["kms"]:
        hex_bytes(measurements["kms"][field])
    if schema == SCHEMA:
        hex_bytes(measurements["kms"]["k256_public_key"], 33)
    require(re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", measurements["app"]["repo_commit"]), "expected full repo_commit")
    require(re.fullmatch(r"[^\s]+/private-ai-launcher@sha256:[0-9a-f]{64}",
                         measurements["app"]["launcher_image"]), "expected pinned launcher_image")


def measurement_rows(measurements):
    validate(measurements)
    rows = [("Release", measurements["release"]), ("Domains", ", ".join(measurements["domains"]))]
    rows += [(f"{group}.{field}", measurements[group][field])
             for group, fields in FIELDS_BY_SCHEMA[measurements["schema"]].items() for field in fields]
    rows += [(f"tls.{hostname}", measurements["tls"][hostname]) for hostname in sorted(measurements["tls"])]
    return dict(rows)


def table_value(value):
    escaped = str(value).replace("|", "&#124;").replace("\n", " ").replace("`", "&#96;")
    return f"`{escaped}`"


def render(measurements):
    return "| Measurement | Value |\n| --- | --- |\n" + "".join(
        f"| {label} | {table_value(value)} |\n" for label, value in measurement_rows(measurements).items()
    )


def release_link(tag):
    require(RELEASE_PATTERN.fullmatch(tag), "invalid gateway release tag")
    return f"[{tag}](https://github.com/{DEFAULT_REPO}/releases/tag/{tag})"


def release_timestamp(value):
    try:
        timestamp = datetime.fromisoformat(value)
    except ValueError:
        timestamp = None
    if timestamp is None or timestamp.utcoffset() is None:
        raise argparse.ArgumentTypeError("expected an ISO 8601 timestamp with a UTC offset or Z")
    return timestamp


def rollout_window(start, end):
    if start is None and end is None:
        return None
    require(start is not None and end is not None, "provide both --window-start and --window-end")
    require(start < end, "--window-end must be later than --window-start")
    return start, end


def format_window(window, zone, *, on_date=None):
    start, end = (timestamp.astimezone(zone) for timestamp in window)
    if start.date() == end.date() and start.tzname() == end.tzname():
        date = "" if start.date() == on_date else start.strftime("%Y-%m-%d ")
        return f"{date}{start:%H:%M}–{end:%H:%M %Z}"
    return f"{start:%Y-%m-%d %H:%M %Z}–{end:%Y-%m-%d %H:%M %Z}"


def rolled_out_status(previous, rolled_out_at, hash_state, window=None):
    validate(previous)
    pacific = ZoneInfo("America/Los_Angeles")
    rolled_out = rolled_out_at.astimezone(pacific)
    when = f"{rolled_out:%Y-%m-%d %H:%M %Z}"
    if window:
        when += f" (rollout window {format_window(window, pacific, on_date=rolled_out.date())})"
    compose_hash = previous["app"]["compose_hash"]
    if hash_state == "rollback":
        state = (f"Its compose hash `{compose_hash}` stays allowed on-chain for a short rollback period; "
                 "this note will say when it is removed.")
    else:
        state = f"You can remove its compose hash `{compose_hash}` from your allowlist; it is no longer allowed on-chain."
    return f"**Status:** rolled out on {when}. Previous release: {release_link(previous['release'])}. {state}"


def superseded_line(tag, rolled_out_at, hash_state):
    rolled_out = rolled_out_at.astimezone(ZoneInfo("America/Los_Angeles"))
    state = ("stays allowed on-chain for a short rollback period"
             if hash_state == "rollback" else "is no longer allowed on-chain")
    return (
        f"**Superseded** by {release_link(tag)}, rolled out on {rolled_out:%Y-%m-%d %H:%M %Z}. "
        f"The compose hash below {state}."
    )


def app_chain(measurements):
    """(name, chain id, public RPC) of the chain holding the measured app contract."""
    kms = measurements["kms"]
    chain = KMS_APP_CHAINS.get(text(kms.get("ca_public_key", kms.get("root_key"))).lower())
    require(chain is not None, f"{measurements['release']}: KMS CA public key has no known app contract chain")
    return chain


def render_comparison(current, new, *, scheduled):
    current_rows, new_rows = (measurement_rows(snapshot) for snapshot in (current, new))
    for rows in (current_rows, new_rows):
        if "kms.root_key" in rows:
            rows["kms.ca_public_key"] = rows.pop("kms.root_key")
    os_values = new["os"]
    gib = os_values["memory_bytes"] / (1 << 30)
    old_chain, new_chain = app_chain(current), app_chain(new)
    cross_chain = old_chain != new_chain
    app_id_label = ("App ID (app contract)" if cross_chain
                    else f"App ID ({new_chain[0]} app contract, chain {new_chain[1]})")
    labels = {
        "app.compose_hash": "Compose hash `sha256(app_compose)`",
        "app.repo_commit": "Gateway source commit",
        "app.app_id": app_id_label,
        "app.launcher_image": "Launcher image",
        "os.image": "OS image",
        "os.image_hash": "OS image hash",
        "os.mrtd": "MRTD",
        "os.rtmr0": f"RTMR0 ({os_values['vcpus']} vCPU, {gib:g} GiB)",
        "os.rtmr1": "RTMR1",
        "os.rtmr2": "RTMR2",
        "kms.ca_public_key": "KMS CA public key (P-256)",
        "kms.k256_public_key": "KMS root public key (secp256k1)",
    }
    for hostname in sorted(current["tls"].keys() | new["tls"].keys()):
        labels[f"tls.{hostname}"] = f"TLS SPKI SHA-256 · {hostname}"
    mark_new = {"app.compose_hash", "os.image", "os.image_hash", "os.mrtd", "os.rtmr1", "os.rtmr2"}
    old_header, new_header = ("Current", "Scheduled") if scheduled else ("Previous", "New")
    table = [f"| Value | {old_header} ({release_link(current['release'])}) | {new_header} |", "| --- | --- | --- |"]
    for field, label in labels.items():
        old_value, new_value = current_rows.get(field), new_rows.get(field)
        if old_value is None and new_value is None:
            continue
        if field == "app.app_id" and cross_chain:
            # The app moves to another chain: name each column's chain, never "Unchanged".
            table.append(f"| {label} | {table_value(old_value)} ({old_chain[0]}, chain {old_chain[1]}) | "
                         f"{table_value(new_value)} ({new_chain[0]}, chain {new_chain[1]}) |")
            continue
        old_cell = table_value(old_value) if old_value is not None else "—"
        if new_value is None:
            new_cell = "—"
        elif new_value == old_value:
            new_cell = "Unchanged"
        else:
            new_cell = table_value(new_value)
            if field in mark_new:
                new_cell += " (**new**)"
        table.append(f"| {label} | {old_cell} | {new_cell} |")
    return "\n".join(table)


def render_release_notes(args):
    measurements = read_json(args.measurements)
    if args.format == "table":
        note_options = (args.previous, args.changes_file, args.window_start, args.window_end, args.rolled_out_at,
                        args.previous_hash_state, args.shortened_notice_reason, args.docker_compose,
                        args.docker_compose_sha256)
        require(all(option is None for option in note_options),
                "release note options require --format stable-notice, stable-release, or rapid-release")
        return render(measurements)

    require(args.previous is not None and args.changes_file is not None,
            "release notes require --previous and --changes-file")
    require(args.docker_compose is not None or args.docker_compose_sha256 is not None,
            "release notes require --docker-compose or --docker-compose-sha256")
    if args.docker_compose is not None:
        raw_compose_hash = hashlib.sha256(args.docker_compose.read_bytes()).hexdigest()
    else:
        raw_compose_hash = hex_bytes(args.docker_compose_sha256, 32).hex()
    previous = read_json(args.previous)
    validate(measurements)
    validate(previous)
    chain_name, _, rpc_url = app_chain(measurements)
    app_chain(previous)  # Rapid notes skip render_comparison; fail early on an unknown previous CA.
    rapid = args.format == "rapid-release"
    scheduled = args.format == "stable-notice"
    channel = "Rapid" if rapid else "Stable"
    prefixes = ("gateway-rapid-",) if rapid else ("gateway-stable-", "gateway-prod-")
    require(all(snapshot["release"].startswith(prefixes) for snapshot in (previous, measurements)),
            f"expected {channel} release tags in both measurements files")
    require(measurements["release"] != previous["release"], "expected different release tags")
    changes = args.changes_file.read_text(encoding="utf-8").strip("\n")
    require(bool(changes.strip()), "--changes-file must contain the What changes Markdown")
    hostnames = measurements["domains"]
    if not rapid:
        # Stable release introductions list the RedPill domains together.
        hostnames = [hostname for hostname in STABLE_NOTE_DOMAINS if hostname in hostnames] + [
            hostname for hostname in hostnames if hostname not in STABLE_NOTE_DOMAINS
        ]
    domains = ", ".join(f"`{hostname}`" for hostname in hostnames)
    sections = [f"{channel} channel measurements for the RedPill gateway ({domains})."]
    window = rollout_window(args.window_start, args.window_end)
    if scheduled:
        require(window is not None, "stable-notice requires --window-start and --window-end")
        require(args.rolled_out_at is None and args.previous_hash_state is None,
                "stable-notice describes a scheduled rollout")
        pacific_window = format_window(window, ZoneInfo("America/Los_Angeles"))
        utc_window = format_window(window, timezone.utc)
        sections.append(
            f"**Status:** scheduled for {pacific_window} ({utc_window}). "
            f"Previous release: {release_link(previous['release'])}."
        )
    else:
        require(args.rolled_out_at is not None and args.previous_hash_state is not None,
                f"{args.format} requires --rolled-out-at and --previous-hash-state")
        sections.append(rolled_out_status(previous, args.rolled_out_at, args.previous_hash_state, window))

    if rapid:
        require(window is None and args.shortened_notice_reason is None,
                "notice options are for Stable releases")
        sections.append(
            "Rapid updates roll out without advance notice. "
            "If you need advance notice before pinned values change, use the Stable channel. "
            "See [Release measurements](https://docs.redpill.ai/guides/release-measurements)."
        )
        measurement_section = f"### Measurements\n\n{render(measurements).rstrip()}"
    else:
        if args.shortened_notice_reason is not None:
            sections.append(text(args.shortened_notice_reason).strip())
        if scheduled:
            sections.append(
                "If you pin gateway measurements, allow both compose hashes during the transition. "
                "Keep the current hash until the rollout is complete."
            )
        else:
            sections.append("If you pin gateway measurements, use the new values below.")
        assets = ("The attached `measurements.json`, `app_compose.json`, and `docker-compose.yml` "
                  "provide the measurements and measured compose.")
        if measurements["os"]["image"] != previous["os"]["image"]:
            assets += f" The gateway OS updates to {measurements['os']['image']}."
        table = render_comparison(previous, measurements, scheduled=scheduled)
        measurement_section = f"### Measurements\n\n\n{assets}\n\n{table}"

    app = measurements["app"]
    compose_hash = app["compose_hash"]
    sections.extend((
        f"### What changes\n\n{changes}",
        measurement_section,
        "`measurements.json` is the machine-readable pin set. "
        f"`app_compose.json` is the exact compact JSON whose SHA-256 is `{compose_hash}`; "
        "it embeds the attached `docker-compose.yml` byte for byte. "
        f"The raw compose file's SHA-256 is `{raw_compose_hash}`; it is a separate file digest, not the compose measurement.",
    ))
    if rapid:
        sections.append("The values were extracted from the live attestation and match every hostname listed above.")
    selector = keccak(text="allowedComposeHashes(bytes32)")[:4].hex()
    rpc = {"jsonrpc": "2.0", "id": 1, "method": "eth_call",
           "params": [{"to": f"0x{app['app_id']}", "data": f"0x{selector}{compose_hash}"}, "latest"]}
    payload = json.dumps(rpc, separators=(",", ":"))
    sections.extend((
        f"Check the on-chain allowlist on {chain_name}:\n\n"
        "```bash\n"
        f"curl -s {rpc_url} -H 'content-type: application/json' -d '{payload}'\n"
        '# "result" ends in ...0001 when the hash is allowed.\n'
        "```",
        "Check that the attached files are the ones this release published (GitHub signs immutable releases):\n\n"
        "```bash\n"
        f"gh release download {measurements['release']} --repo Dstack-TEE/private-ai-gateway\n"
        + "".join(f"gh release verify-asset {measurements['release']} {name} --repo Dstack-TEE/private-ai-gateway\n"
                  for name in ("measurements.json", "app_compose.json", "docker-compose.yml"))
        + "```",
        "Do not pin `instance-id`, `report_data`, RTMR3 or `workload_keyset_digest`; "
        "they vary per instance or change at keyset renewal.",
    ))
    return "\n\n".join(sections) + "\n"


def release_measurements(repo):
    require(re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo), "expected owner/repo")
    headers = {"Accept": "application/vnd.github+json", "X-GitHub-Api-Version": "2022-11-28"}
    token = os.environ.get("GITHUB_TOKEN")
    if token:
        headers["Authorization"] = f"Bearer {token}"
    with requests.Session() as session:
        releases_by_channel = {}
        url = f"https://api.github.com/repos/{repo}/releases?per_page=100"
        while url:
            response = session.get(url, headers=headers, timeout=(10, 60))
            response.raise_for_status()
            page = response.json()
            require(isinstance(page, list) and all(isinstance(release, dict) for release in page),
                    "GitHub releases response must be a list of objects")
            for release in page:
                if release["draft"]:
                    continue
                tag = RELEASE_PATTERN.fullmatch(release["tag_name"])
                if tag:
                    prefix, day, sequence = tag.groups()
                    channel = "stable" if prefix == "prod" else prefix
                    key = (day, int(sequence or 1), prefix == "stable")
                    releases_by_channel.setdefault(channel, []).append((key, release))
            url = response.links.get("next", {}).get("url")
        snapshots_by_channel = {}
        for channel, releases in releases_by_channel.items():
            published = [(key, release) for key, release in releases if not release["prerelease"]]
            if not published:
                continue
            latest_key, latest = max(published, key=lambda item: item[0])
            accepted = [latest] + [release for key, release in releases if release["prerelease"] and key > latest_key]
            snapshots = []
            for release in accepted:
                assets = [asset for asset in release["assets"] if asset["name"] == "measurements.json"]
                require(len(assets) == 1, f"{release['tag_name']}: missing or duplicate measurements.json release asset")
                # Do not send the API token to release-download hosts.
                asset_response = session.get(assets[0]["browser_download_url"], timeout=(10, 60))
                asset_response.raise_for_status()
                measurements = asset_response.json()
                validate(measurements)
                require(measurements["release"] == release["tag_name"], "asset release != release tag")
                snapshots.append(measurements)
            snapshots_by_channel[channel] = snapshots
    require(snapshots_by_channel, "no published gateway release found in either channel")
    return snapshots_by_channel


def stable(measurements):
    return {key: sorted(value) if key == "domains" else value
            for key, value in measurements.items() if key != "release"}


def for_snapshot(measurements, snapshot):
    """Project live measurements onto the domains and schema of a published snapshot."""
    tls = {hostname: measurements["tls"][hostname] for hostname in snapshot["domains"]
           if hostname in measurements["tls"]}
    measurements = {**measurements, "domains": sorted(tls), "tls": tls}
    if snapshot["schema"] == LEGACY_SCHEMA:
        return {**measurements, "schema": LEGACY_SCHEMA, "kms": {"root_key": measurements["kms"]["ca_public_key"]}}
    return measurements


def check(repo, *, summary=False):
    candidates_by_domain = {}
    for channel, snapshots in release_measurements(repo).items():
        for snapshot in snapshots:
            for hostname in snapshot["domains"]:
                domain_channel, candidates = candidates_by_domain.setdefault(hostname, (channel, []))
                if domain_channel != channel:
                    print(f"error: {hostname} appears in both Stable and Rapid release measurements", file=sys.stderr)
                    return 1
                candidates.append(snapshot)
    failures = []
    for hostname, (_, candidates) in sorted(candidates_by_domain.items()):
        try:
            report, served_spki = fetch_attestation_for_check(f"https://{hostname}")
            live, _, _ = extract(report, candidates[0]["release"])
            match = next((snapshot for snapshot in candidates
                          if stable(for_snapshot(live, snapshot)) == stable(snapshot)
                          and served_spki == snapshot["tls"][hostname]), None)
            if match:
                print(f"{hostname}: matches {match['release']}")
                continue
            if summary:
                failures.append(f"{hostname}: no accepted release matches")
                continue
            expected_spkis = ", ".join(f"{snapshot['release']}={snapshot['tls'][hostname]}" for snapshot in candidates)
            failures.append(f"{hostname}: no accepted release matches\n"
                            f"served TLS SPKI SHA-256={served_spki}; expected {expected_spkis}\n" + "\n".join(
                "".join(difflib.unified_diff(
                    json.dumps(stable(snapshot), sort_keys=True, indent=2).splitlines(keepends=True),
                    json.dumps(stable(for_snapshot(live, snapshot)), sort_keys=True, indent=2).splitlines(keepends=True),
                    fromfile=snapshot["release"], tofile=f"live/{hostname}",
                )) for snapshot in candidates
            ))
        except AttestationUnavailable as exc:
            attempts = len(CHECK_RETRY_DELAYS) + 1
            detail = f": {exc}" if not summary else ""
            failures.append(f"{hostname}: attestation unavailable after {attempts} attempts{detail}")
        except (OSError, ValueError, KeyError, TypeError, struct.error, requests.RequestException, yaml.YAMLError) as exc:
            detail = "cannot validate attestation" if summary else str(exc)
            failures.append(f"{hostname}: {detail}")
    if failures:
        print("\n".join(failures), file=sys.stderr)
        return 1
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    extraction = commands.add_parser("extract", help="extract live measurements or predict a compose update")
    source = extraction.add_mutually_exclusive_group(required=True)
    source.add_argument("--url", help="HTTPS gateway base URL")
    source.add_argument("--attestation", type=Path, help="captured public attestation JSON")
    extraction.add_argument("--resolve", help="host:ip (direct connection, retaining SNI and certificate validation)")
    extraction.add_argument("--release", required=True,
                            help="gateway-stable-YYYY-MM-DD[-N] or gateway-rapid-YYYY-MM-DD[-N] "
                                 "(earlier Stable tags use gateway-prod-YYYY-MM-DD[-N])")
    extraction.add_argument("--compose", type=Path, help="predict compose/source/image from new Docker Compose YAML")
    extraction.add_argument("--domains", help="comma-separated attested hostnames to publish (default: all)")
    extraction.add_argument("--out", type=Path, default=Path("."))
    rendering = commands.add_parser("render", help="render a Markdown values table or full release notes")
    rendering.add_argument("measurements", type=Path)
    rendering.add_argument("--format", choices=("table", "stable-notice", "stable-release", "rapid-release"),
                           default="table")
    rendering.add_argument("--previous", type=Path, help="previous release's measurements.json")
    rendering.add_argument("--changes-file", type=Path, help="Markdown content for What changes")
    rendering.add_argument("--shortened-notice-reason", help="public paragraph explaining a shortened Stable notice")
    compose_digest = rendering.add_mutually_exclusive_group()
    compose_digest.add_argument("--docker-compose", type=Path, help="raw docker-compose.yml whose SHA-256 to publish")
    compose_digest.add_argument("--docker-compose-sha256", help="known SHA-256 of the raw docker-compose.yml")
    status = commands.add_parser("status", help="render the rolled-out status line")
    status.add_argument("--previous", required=True, type=Path, help="previous release's measurements.json")
    superseded = commands.add_parser("superseded", help="render the superseded release banner")
    superseded.add_argument("--release", required=True, help="tag of the replacement release")
    for command in (rendering, status):
        command.add_argument("--window-start", type=release_timestamp, help="rollout start timestamp with UTC offset")
        command.add_argument("--window-end", type=release_timestamp, help="rollout end timestamp with UTC offset")
    for command in (rendering, status, superseded):
        command.add_argument("--rolled-out-at", type=release_timestamp, required=command is not rendering,
                             help="rollout timestamp with UTC offset")
        command.add_argument("--previous-hash-state", choices=("rollback", "removed"),
                             required=command is not rendering, help="on-chain state of the previous compose hash")
    checking = commands.add_parser("check", help="compare every release domain to live measurements")
    checking.add_argument("--repo", default=DEFAULT_REPO)
    checking.add_argument("--summary", action="store_true", help="omit raw evidence and errors from check output")
    args = parser.parse_args(argv)
    try:
        if args.command == "extract":
            require(not args.resolve or args.url, "--resolve requires --url")
            report = fetch_attestation(args.url, args.resolve)[0] if args.url else read_json(args.attestation)
            compose = args.compose.read_text(encoding="utf-8") if args.compose else None
            domains = [hostname.strip() for hostname in args.domains.split(",")] if args.domains is not None else None
            measurements, app_compose, docker_compose = extract(report, args.release, compose, domains=domains)
            args.out.mkdir(parents=True, exist_ok=True)
            for filename, content in (("measurements.json", json_text(measurements)),
                                      ("app_compose.json", app_compose), ("docker-compose.yml", docker_compose)):
                (args.out / filename).write_text(content, encoding="utf-8")
            print(json_text(measurements), end="")
            if args.compose:
                print("Prediction: only compose hash, source pin, and launcher image are recomputed; "
                      "other measurements are carried forward and require post-deploy verification.", file=sys.stderr)
            return 0
        if args.command == "render":
            print(render_release_notes(args), end="")
            return 0
        if args.command == "status":
            window = rollout_window(args.window_start, args.window_end)
            print(rolled_out_status(read_json(args.previous), args.rolled_out_at, args.previous_hash_state, window))
            return 0
        if args.command == "superseded":
            print(superseded_line(args.release, args.rolled_out_at, args.previous_hash_state))
            return 0
        return check(args.repo, summary=args.summary)
    except (OSError, ValueError, KeyError, TypeError, OverflowError, struct.error,
            requests.RequestException, yaml.YAMLError) as exc:
        detail = "cannot load release measurements" if args.command == "check" and args.summary else str(exc)
        print(f"error: {detail}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
