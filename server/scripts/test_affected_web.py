#!/usr/bin/env python3
"""Affected-check planner tests for the web client and browser reader."""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from affected import WorkspaceRoutes, plan
from test_affected import PACKAGES, ROOT, package


class AffectedWebTests(unittest.TestCase):
    def test_apps_web_inputs_trigger_web_core_and_js_checks(self):
        packages = [
            *[p for p in PACKAGES if p["name"] != "checklist-difftest"],
            package("checklist-web-core", ["checklist-domain"]),
            package("checklist-web-gateway", ["checklist-domain"]),
            package("checklist-difftest", ["checklist-server"], [
                ("browser_reader", "tests/browser_reader.rs"),
                ("identity", "tests/identity.rs"),
            ]),
        ]
        routes = WorkspaceRoutes(ROOT, packages)
        for path in ("apps/web/main.js", "apps/web/style.css", "apps/web/index.html"):
            _, commands, gates = plan(ROOT, {path}, "check", routes=routes)
            self.assertIn(
                ["cargo", "check", "--locked", "-p", "checklist-web-core", "--target", "wasm32-unknown-unknown"],
                commands,
            )
            self.assertIn(["node", "--test", "../apps/web/events.test.js"], commands)
            self.assertEqual(gates, set())
        _, commands, gates = plan(
            ROOT, {"crates/checklist-web-gateway/src/proxy.rs"}, "test", routes=routes
        )
        self.assertIn("browser_reader", gates)
        self.assertIn(["cargo", "test", "--locked", "-p", "checklist-web-gateway"], commands)


if __name__ == "__main__":
    unittest.main()
