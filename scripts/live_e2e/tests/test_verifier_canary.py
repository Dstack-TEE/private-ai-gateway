"""Offline regression checks for live canary decisions."""

import json
import subprocess
import unittest
from unittest.mock import patch

from scripts import verifier_canary as canary


class CanaryTests(unittest.TestCase):
    def test_router_expectations_are_provider_specific(self):
        reply = {"result": "verified"}
        self.assertEqual(canary.classify("near-ai", reply), "verified")
        self.assertEqual(canary.classify("tinfoil", reply), "degraded")

    def test_missing_or_changed_router_facts_fail_without_retry(self):
        for claims in (
            {"router_gpus": 0},
            {"router_debug": False},
            {"router_gpus": 1, "router_debug": False},
            {"router_gpus": 0, "router_debug": True},
            {"router_gpus": False, "router_debug": False},
            {"router_gpus": 0, "router_debug": 0},
        ):
            reply = {"result": "verified", "provider_claims": claims}
            with self.subTest(claims=claims), patch.object(
                subprocess, "check_output", return_value=json.dumps(reply)
            ) as bridge:
                self.assertEqual(canary.verify("tinfoil")[0], "degraded")
                bridge.assert_called_once()

    def test_rejections_stop_immediately(self):
        for reply in (
            {"result": "failed", "reason": "invalid signature"},
            {"result": "failed", "reason": "Read timed out"},
            {"result": "failed", "failure": "provenance_not_accepted"},
            {"result": "failed", "failure": "no_channel_binding", "reason": "timed out"},
        ):
            with self.subTest(reply=reply), patch.object(
                subprocess, "check_output", return_value=json.dumps(reply)
            ) as bridge:
                self.assertEqual(canary.verify("tinfoil")[0], reply.get("failure", "failed"))
                bridge.assert_called_once()

    @patch.object(canary.time, "sleep")
    def test_transport_retry_and_exhaustion(self, sleep):
        timeout = subprocess.TimeoutExpired("bridge", 90)
        transient = json.dumps({
            "result": "failed",
            "failure": "evidence_unavailable",
            "reason": "Server error '503 Service Unavailable'",
        })
        success = json.dumps({
            "result": "verified",
            "provider_claims": {"release_tag": "v1", "router_gpus": 0, "router_debug": False},
        })
        with patch.object(subprocess, "check_output", side_effect=[timeout, transient, success]):
            self.assertEqual(canary.verify("tinfoil"), ("verified", "v1"))
        unavailable = json.dumps({"result": "failed", "failure": "evidence_unavailable"})
        with patch.object(subprocess, "check_output", return_value=unavailable) as bridge:
            self.assertEqual(canary.verify("tinfoil")[0], "evidence_unavailable")
            self.assertEqual(bridge.call_count, 3)
        with patch.object(subprocess, "check_output", side_effect=timeout) as bridge:
            self.assertEqual(canary.verify("near-ai")[0], "network_error")
            self.assertEqual(bridge.call_count, 3)

    def test_one_issue_per_provider_until_recovery(self):
        issues = []
        events = []

        def gh(command, *args):
            if command == "list":
                return json.dumps(issues)
            events.append(command)
            if command == "create":
                issues.append({"title": args[args.index("--title") + 1], "number": 42})
            else:
                self.assertEqual(args[0], "42")
                if command == "close":
                    self.assertIn("--comment", args)
                    issues.clear()

        with patch.object(canary, "gh", gh):
            for verdict in ("degraded", "degraded", "verified", "verified"):
                canary.reconcile({"near-ai": "verified", "tinfoil": verdict}, "https://example.org/run")
        self.assertEqual(events, ["create", "comment", "close"])
