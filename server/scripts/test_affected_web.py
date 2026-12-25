#!/usr/bin/env python3
"""Affected-check planner tests for the web client and browser reader."""

import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from affected import WorkspaceRoutes, plan
from test_affected import PACKAGES, ROOT, UNI, package

WEB_TESTS = [
    "node",
    "../apps/web/testing/every-test.js",
    "../apps/web/events.test.js",
    "../apps/web/workspace.test.js",
    "../apps/web/core.test.js",
    "../apps/web/media.test.js",
    "../apps/web/session.test.js",
    "../apps/web/host.test.js",
    "../apps/web/write.test.js",
    "../apps/web/request-pane.test.js",
    "../apps/web/edge.test.js",
    "../apps/web/places.test.js",
    "../apps/web/long-lists.test.js",
    "../apps/web/takes.test.js",
    "../apps/web/takes-browser.test.js",
    "../apps/web/takes-loading.test.js",
    "../apps/web/stills-browser.test.js",
]


def web_routes():
    packages = [
        *[p for p in PACKAGES if p["name"] != "checklist-difftest"],
        package("checklist-web-core", ["checklist-domain"]),
        package("checklist-web-gateway", ["checklist-domain"]),
        package("checklist-transfer-edge", []),
        package("checklist-difftest", ["checklist-server"], [
            ("browser_owner_writes", "tests/browser_owner_writes.rs"),
            ("browser_reader", "tests/browser_reader.rs"),
            ("browser_reader_m2", "tests/browser_reader_m2.rs"),
            ("browser_reader_m3", "tests/browser_reader_m3.rs"),
            ("identity", "tests/identity.rs"),
        ]),
    ]
    return WorkspaceRoutes(ROOT, packages)


class AffectedWebTests(unittest.TestCase):
    def test_apps_web_inputs_trigger_web_core_and_js_checks(self):
        routes = web_routes()
        for path in ("apps/web/main.js", "apps/web/style.css", "apps/web/index.html"):
            _, commands, gates = plan(ROOT, {path}, "check", routes=routes)
            self.assertIn(
                ["cargo", "check", "--locked", "-p", "checklist-web-core", "--target", "wasm32-unknown-unknown"],
                commands,
            )
            self.assertIn(WEB_TESTS, commands)
            self.assertEqual(gates, set())

    def test_the_cases_shared_with_the_mac_app_trigger_the_js_checks(self):
        _, commands, gates = plan(
            ROOT, {"apps/macos/Tests/Shared/take-pieces.json"}, "test", routes=web_routes()
        )
        self.assertIn(WEB_TESTS, commands)
        self.assertEqual(gates, set())

    @unittest.skipUnless(shutil.which("node"), "no node")
    def test_the_web_runner_fails_by_name_when_a_test_is_skipped(self):
        runner = Path(__file__).resolve().parents[2] / "apps/web/testing/every-test.js"
        cases = {
            "test('fine', () => {});": (0, ""),
            "test('busy', t => { t.skip('too busy'); });": (1, "- busy: too busy"),
            "test('wrong', () => { throw new Error('no'); });": (1, ""),
        }
        with tempfile.TemporaryDirectory() as folder:
            for source, (code, words) in cases.items():
                path = Path(folder) / "one.test.mjs"
                path.write_text(f"import {{test}} from 'node:test';\n{source}\n")
                run = subprocess.run(["node", runner, path], capture_output=True, text=True, check=False)
                self.assertEqual(run.returncode, code, run.stdout + run.stderr)
                self.assertIn(words, run.stderr)

    def test_gateway_inputs_trigger_browser_reader_gates(self):
        _, commands, gates = plan(
            ROOT, {"crates/checklist-web-gateway/src/proxy.rs"}, "test", routes=web_routes()
        )
        self.assertIn("browser_reader", gates)
        self.assertIn("browser_reader_m2", gates)
        self.assertIn("browser_reader_m3", gates)
        self.assertIn("browser_owner_writes", gates)
        self.assertIn(["cargo", "test", "--locked", "-p", "checklist-web-gateway", *UNI], commands)

    def test_transfer_edge_inputs_trigger_the_m3_gate(self):
        _, commands, gates = plan(
            ROOT, {"crates/checklist-transfer-edge/src/transfer_edge/db/grant.rs"},
            "test", routes=web_routes(),
        )
        self.assertIn("browser_reader_m3", gates)
        self.assertTrue(any(
            "checklist-difftest" in command and "browser_reader_m3" in command
            for command in commands
        ))

    def test_m2_reader_inputs_trigger_the_m2_gate(self):
        _, commands, gates = plan(
            ROOT, {"crates/checklist-difftest/tests/browser_reader_m2/bounds.rs"}, "test", routes=web_routes()
        )
        self.assertIn("browser_reader_m2", gates)
        self.assertIn(
            ["cargo", "test", "--locked", "-p", "checklist-difftest", "--test", "browser_reader_m2", *UNI],
            commands,
        )


if __name__ == "__main__":
    unittest.main()
