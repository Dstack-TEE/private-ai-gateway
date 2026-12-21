"""Check public attestation through the gateway bridge, without inference credentials."""

import argparse
import json
import os
import re
import subprocess
import sys
import time
from importlib.metadata import version
from pathlib import Path

BRIDGE = Path(__file__).with_name("private_ai_provider_verifier.py")
PROVIDERS = {
    "tinfoil": {"url_origin": "https://inference.tinfoil.sh"},
    "near-ai": {"url_origin": "https://cloud-api.near.ai", "model_id": "Qwen/Qwen3.8-27B"},
}


def classify(reply: dict) -> str:
    if not isinstance(reply, dict) or reply.get("result") not in ("verified", "failed"):
        return "bridge_error"
    failure = reply.get("failure")
    if reply["result"] == "verified":
        return "bridge_error" if failure else "verified"
    if failure not in (None, "evidence_unavailable"):
        if failure in ("provenance_not_accepted", "no_channel_binding", "evidence_invalid",
                       "binding_mismatch", "verifier_misconfigured"):
            return failure
        return "failed"
    # Tinfoil wraps fetch and verification errors in the same generic failure.
    # Retry only recognizable transport failures. Unknown errors fail closed.
    if re.search(
        r"timed out|ReadTimeout|ConnectTimeout|TimeoutError|connection (reset|refused|aborted)|"
        r"failed to resolve|temporary failure in name resolution|network is unreachable|"
        r"\b(?:429|50[0234]) (?:Client|Server) Error",
        str(reply.get("reason", "")), re.I,
    ):
        return "network_error"
    return failure or "failed"


def verify(provider: str) -> tuple[str, str]:
    request = json.dumps({"provider": provider, **PROVIDERS[provider]})
    for attempt in range(3):
        if attempt:
            time.sleep(5 * attempt)
        try:
            raw = subprocess.check_output(
                [sys.executable, str(BRIDGE)], input=request, text=True, timeout=90
            )
            reply = json.loads(raw)
        except subprocess.TimeoutExpired:
            print(f"{provider}: bridge timed out")
            continue
        except (subprocess.CalledProcessError, json.JSONDecodeError) as exc:
            print(f"{provider}: {exc}")
            return "bridge_error", "—"
        verdict = classify(reply)
        if verdict == "bridge_error":
            return verdict, "—"
        if verdict != "verified":
            print(f"{provider}: {verdict}: {str(reply.get('reason', ''))[:500]!r}")
        if verdict != "network_error":
            claims = reply.get("provider_claims")
            tag = claims.get("release_tag") if isinstance(claims, dict) else None
            if isinstance(tag, str) and re.fullmatch(r"[\w.+/-]{1,100}", tag):
                return verdict, tag
            return verdict, "—"
    return "network_error", "—"


def gh(*args: str) -> str:
    return subprocess.check_output(["gh", "issue", *args], text=True, timeout=45)


def reconcile(results: dict[str, str], run: str) -> None:
    issues = json.loads(gh(
        "list", "--app", "github-actions", "--state", "open",
        "--search", '"Verifier canary" in:title', "--json", "title,number",
    ))
    existing = {issue["title"]: str(issue["number"]) for issue in issues}
    for provider, verdict in results.items():
        title = f"Verifier canary failed for {provider}"
        number = existing.get(title)
        body = f"{provider}: {verdict} in [scheduled run]({run})."
        if verdict == "verified":
            if number:
                gh("close", number, "--comment", body)
        elif number:
            gh("comment", number, "--body", body)
        else:
            gh("create", "--title", title, "--body", body)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--issues", action="store_true", help="reconcile scheduled check results")
    if parser.parse_args().issues:
        repo = f"{os.environ['GITHUB_SERVER_URL']}/{os.environ['GITHUB_REPOSITORY']}"
        run = f"{repo}/actions/runs/{os.environ['GITHUB_RUN_ID']}"
        reconcile(json.loads(os.environ["RESULTS"]), run)
        return 0

    rows = ["| Provider | Verdict | SDK | Release |", "|---|---|---|---|"]
    results = {}
    for provider in PROVIDERS:
        verdict, tag = verify(provider)
        results[provider] = verdict
        if provider == "tinfoil":
            sdk = f"tinfoil {version('tinfoil')}"
        else:
            sdk = "vendored + dstack-verifier 0.6.3"
        rows.append(f"| {provider} | {verdict} | {sdk} | {tag} |")
    summary = "\n".join(rows)
    print(summary)
    if path := os.getenv("GITHUB_STEP_SUMMARY"):
        with open(path, "a", encoding="utf-8") as stream:
            print(summary, file=stream)
    if path := os.getenv("GITHUB_OUTPUT"):
        with open(path, "a", encoding="utf-8") as stream:
            print(f"results={json.dumps(results)}", file=stream)
    return int(any(result != "verified" for result in results.values()))


if __name__ == "__main__":
    sys.exit(main())
