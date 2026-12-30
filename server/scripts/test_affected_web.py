#!/usr/bin/env python3
"""Affected-check planner tests for the web client and browser reader."""

import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from affected import WorkspaceRoutes, plan
from affected_web import _web_reverse_graph, affected_web_tests, web_tests
from test_affected import PACKAGES, ROOT, UNI, package

WEB_FOLDER = Path(__file__).resolve().parents[2] / "apps/web"
RUNNER = ["node", "../apps/web/testing/every-test.js"]


def files_with_tests():
    """What the folder has, read in another way than the planner does, and with any ending."""
    return {
        os.path.relpath(os.path.join(parent, name), WEB_FOLDER)
        for parent, _, names in os.walk(WEB_FOLDER) for name in names if ".test." in name
    }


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
    def assert_runs_every_web_test(self, commands):
        runs = [command for command in commands if command[:2] == RUNNER]
        self.assertEqual(len(runs), 1)
        names = [path.removeprefix("../apps/web/") for path in runs[0][2:]]
        self.assertEqual(files_with_tests() - set(names), set(), "the checks would skip these web tests")
        self.assertEqual(names, sorted(files_with_tests()))

    def test_a_new_web_test_file_joins_the_checks_by_itself(self):
        with tempfile.TemporaryDirectory() as name:
            folder = Path(name)
            with self.assertRaises(FileNotFoundError):
                web_tests(folder)
            (folder / "deeper").mkdir()
            for path in ("b.test.js", "a.test.js", "deeper/c.test.js", "main.js"):
                (folder / path).touch()
            self.assertEqual(web_tests(folder), ["a.test.js", "b.test.js", "deeper/c.test.js"])

    def test_apps_web_inputs_trigger_web_core_and_js_checks(self):
        routes = web_routes()
        for path in ("apps/web/main.js", "apps/web/style.css", "apps/web/index.html"):
            _, commands, gates = plan(ROOT, {path}, "check", routes=routes)
            self.assertIn(
                ["cargo", "check", "--locked", "-p", "checklist-web-core", "--target", "wasm32-unknown-unknown"],
                commands,
            )
            self.assert_runs_every_web_test(commands)
            self.assertEqual(gates, set())

    def test_the_cases_shared_with_the_mac_app_trigger_the_js_checks(self):
        _, commands, gates = plan(
            ROOT, {"apps/macos/Tests/Shared/take-pieces.json"}, "test", routes=web_routes()
        )
        self.assert_runs_every_web_test(commands)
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

    def test_leaf_web_module_routes_only_affected_subset(self):
        routes = web_routes()
        _, commands, gates = plan(ROOT, {"apps/web/desktop-adapter.js"}, "test", routes=routes)
        self.assertEqual(gates, set())
        runs = [cmd for cmd in commands if cmd[:2] == RUNNER]
        self.assertEqual(len(runs), 1)
        self.assertEqual(runs[0][2], "--subset")
        selected = {path.removeprefix("../apps/web/") for path in runs[0][3:]}
        self.assertTrue({"desktop-adapter.test.js", "desktop-adapter-security.test.js"} <= selected)
        self.assertLess(len(selected), 10, f"expected tight leaf subset, got {len(selected)}")

        _, notice_cmds, _ = plan(ROOT, {"apps/web/release-notice.js"}, "test", routes=routes)
        notice_runs = [cmd for cmd in notice_cmds if cmd[:2] == RUNNER]
        self.assertEqual(len(notice_runs), 1)
        self.assertEqual(notice_runs[0][2], "--subset")
        notice_selected = {path.removeprefix("../apps/web/") for path in notice_runs[0][3:]}
        self.assertIn("release-notice-browser.test.js", notice_selected)
        self.assertIn("workspace-info.test.js", notice_selected)
        self.assertLess(len(notice_selected), len(web_tests()) // 2)

    def test_leaf_web_test_edit_runs_only_itself_and_importers(self):
        routes = web_routes()
        _, commands, _ = plan(ROOT, {"apps/web/write.test.js"}, "test", routes=routes)
        runs = [cmd for cmd in commands if cmd[:2] == RUNNER]
        self.assertEqual(runs, [[*RUNNER, "--subset", "../apps/web/write.test.js"]])

    def test_dependency_graph_follows_static_dynamic_css_and_html_edges(self):
        with tempfile.TemporaryDirectory() as name:
            folder = Path(name)
            (folder / "leaf.js").write_text("export const x = 1;\n")
            (folder / "mid.js").write_text("export {x} from './leaf.js';\n")
            (folder / "dyn.js").write_text("export const load = () => import('./mid.js');\n")
            (folder / "other.js").write_text("export const y = 2;\n")
            (folder / "part.css").write_text(".a { color: red; }\n")
            (folder / "theme.css").write_text("@import './part.css';\n")
            (folder / "widget.html").write_text("<link rel='stylesheet' href='./theme.css'><script src='./other.js'></script>\n")
            (folder / "dyn.test.js").write_text("import {load} from './dyn.js';\n")
            (folder / "other.test.js").write_text("import {y} from './other.js';\n")
            (folder / "widget.test.js").write_text("const u = new URL('./widget.html', import.meta.url);\n")
            (folder / "leaf-browser.test.js").write_text("// browser test for leaf\n")
            (folder / "unreferenced.js").write_text("export const z = 3;\n")

            self.assertEqual(
                affected_web_tests({"apps/web/leaf.js"}, folder),
                (False, ["dyn.test.js", "leaf-browser.test.js"]),
            )
            self.assertEqual(
                affected_web_tests({"apps/web/part.css"}, folder),
                (False, ["widget.test.js"]),
            )
            self.assertEqual(
                affected_web_tests({"apps/web/other.test.js"}, folder),
                (False, ["other.test.js"]),
            )
            # Unreferenced or deleted files fall back safely to the full suite.
            self.assertTrue(affected_web_tests({"apps/web/unreferenced.js"}, folder)[0])
            self.assertTrue(affected_web_tests({"apps/web/deleted.js"}, folder)[0])
            self.assertTrue(affected_web_tests({"apps/web/testing/browser.js"}, folder)[0])

    def test_shared_web_infra_and_wasm_core_keep_full_suite_fallback(self):
        routes = web_routes()
        for path in (
            "apps/web/asset_manifest.py",
            "apps/web/tokens.css",
            "apps/web/testing/browser.js",
            "apps/web/testing/browser-pool.js",
            "apps/web/testing/every-test.js",
            "crates/checklist-web-core/src/lib.rs",
        ):
            with self.subTest(path=path):
                _, commands, _ = plan(ROOT, {path}, "test", routes=routes)
                self.assert_runs_every_web_test(commands)

    def test_multiline_root_relative_and_inline_harness_edges(self):
        with tempfile.TemporaryDirectory() as name:
            folder = Path(name)
            (folder / "a.js").write_text("export const a = 1;\n")
            (folder / "b.js").write_text("export {\n  a,\n} from './a.js';\n")
            (folder / "c.js").write_text("export const c = 2;\n")
            (folder / "d.css").write_text(".d { color: blue; }\n")
            (folder / "multi.test.js").write_text("import {\n  a,\n} from './b.js';\n")
            (folder / "other.test.js").write_text("export const untouched = true;\n")
            (folder / "harness.test.js").write_text(
                "const html = `<link href='/d.css'><script src='/c.js'></script>`;\n"
                "const x = () => import('/a.js');\n"
            )
            self.assertEqual(
                affected_web_tests({"apps/web/a.js"}, folder),
                (False, ["harness.test.js", "multi.test.js"]),
            )
            self.assertEqual(affected_web_tests({"apps/web/c.js"}, folder), (False, ["harness.test.js"]))
            self.assertEqual(affected_web_tests({"apps/web/d.css"}, folder), (False, ["harness.test.js"]))

    def test_real_web_multiline_harness_and_shell_routing(self):
        cases = [
            ("ticket-routes.js", {"ticket-routes.test.js"}),
            ("ticket-intents.js", {"ticket-intents.test.js", "t5-detail-edit-browser.test.js", "t6-groups-browser.test.js"}),
            ("workspace-agents-place.js", {"workspace-agents-place.test.js"}),
            ("workspace-admin-controller.js", {"workspace-admin-rounds-fixture.test.js"}),
            ("workspace-admin-rounds-page.js", {"workspace-admin-rounds-fixture.test.js"}),
            ("workspace-boot.js", {
                "workspace-info.test.js", "workspace-overview-browser.test.js",
                "workspace-registry-browser.test.js", "t3-detail-production-browser.test.js",
                "takes-browser.test.js", "owner-parity-browser.test.js",
            }),
            ("app.js", {"core.test.js", "t3-detail-production-browser.test.js", "takes-browser.test.js"}),
            ("dom.js", {"workspace-agents-place.test.js"}),
            ("read.js", {"t3-detail-interactive-browser.test.js", "workspace-registry-browser.test.js"}),
            ("detail-work.js", {"t7-work-browser.test.js"}),
            ("detail-files.js", {"t4-notes-browser.test.js"}),
            ("detail-notes.js", {"t4-notes-browser.test.js"}),
            ("write-view.js", {"t4-notes-browser.test.js"}),
            ("detail-edit.js", {"t5-detail-edit-browser.test.js"}),
            ("detail-ticket.js", {"t3-detail-browser.test.js"}),
            ("test-results.js", {"t3-detail-browser.test.js"}),
            ("detail-pane.js", {"t3-detail-interactive-browser.test.js"}),
            ("detail-view.js", {"t3-detail-interactive-browser.test.js"}),
            ("rich-draw.js", {"t3-detail-interactive-browser.test.js"}),
            ("routes.js", {"t3-detail-interactive-browser.test.js"}),
            ("batch-view.js", {"t6-groups-browser.test.js"}),
            ("bulk-bar.js", {"t6-groups-browser.test.js"}),
            ("epic-detail.js", {"t6-groups-browser.test.js"}),
            ("epics-view.js", {"t6-groups-browser.test.js"}),
            ("triage-detail.js", {"t6-groups-browser.test.js"}),
            ("media-chunk.js", {"rounds-browser.test.js", "rounds-visit-browser.test.js"}),
            ("testing/round-page.js", {"rounds-browser.test.js", "rounds-visit-browser.test.js"}),
        ]
        graph = _web_reverse_graph(WEB_FOLDER)
        for rel, expected in cases:
            with self.subTest(rel=rel):
                _, selected = affected_web_tests({f"apps/web/{rel}"}, rdeps=graph)
                missing = expected - set(selected)
                self.assertEqual(missing, set(), f"{rel} omitted {missing}")

    def test_index_stylesheets_route_to_full_app_and_harness_browser_tests(self):
        cases = [
            ("work.css", {"t7-work-browser.test.js", "takes-browser.test.js", "owner-parity-browser.test.js"}),
            ("notes.css", {"t4-notes-browser.test.js", "takes-browser.test.js"}),
            ("detail.css", {"t3-detail-browser.test.js", "t3-detail-interactive-browser.test.js", "takes-browser.test.js"}),
            ("rich.css", {"t3-detail-browser.test.js", "t3-detail-interactive-browser.test.js", "takes-browser.test.js"}),
            ("groups.css", {"t6-groups-browser.test.js", "takes-browser.test.js"}),
            ("media.css", {"rounds-browser.test.js", "takes-browser.test.js"}),
            ("media-cards.css", {"takes-browser.test.js", "owner-parity-browser.test.js"}),
            ("lists.css", {"folded-lists-browser.test.js", "takes-browser.test.js"}),
            ("edit.css", {"takes-browser.test.js", "owner-parity-browser.test.js"}),
            ("workspace-info.css", {"takes-browser.test.js", "owner-parity-browser.test.js"}),
        ]
        graph = _web_reverse_graph(WEB_FOLDER)
        for rel, expected in cases:
            with self.subTest(rel=rel):
                full, selected = affected_web_tests({f"apps/web/{rel}"}, rdeps=graph)
                self.assertFalse(full, f"{rel} should route as subset, not full suite")
                missing = expected - set(selected)
                self.assertEqual(missing, set(), f"{rel} omitted {missing}")

    def test_every_web_source_file_routes_to_its_direct_test_importers(self):
        import re
        from_re = re.compile(r"""\bfrom\s*['"]([./][^'"]+\.js)['"]""")
        rdeps_check = {}
        for test_name in web_tests():
            text = (WEB_FOLDER / test_name).read_text(encoding="utf-8", errors="ignore")
            for spec in from_re.findall(text):
                base = WEB_FOLDER if spec.startswith("/") else (WEB_FOLDER / test_name).parent
                cand = (base / spec.lstrip("/")).resolve()
                if cand.is_relative_to(WEB_FOLDER.resolve()) and cand.is_file():
                    rel = cand.relative_to(WEB_FOLDER.resolve()).as_posix()
                    if not rel.endswith(".test.js") and not rel.startswith("testing/"):
                        rdeps_check.setdefault(rel, set()).add(test_name)
        graph = _web_reverse_graph(WEB_FOLDER)
        for src_rel, direct_tests in sorted(rdeps_check.items()):
            _, selected = affected_web_tests({f"apps/web/{src_rel}"}, rdeps=graph)
            missing = direct_tests - set(selected)
            self.assertEqual(missing, set(), f"{src_rel} missed direct importer tests: {missing}")

    @unittest.skipUnless(shutil.which("node"), "no node")
    def test_every_test_subset_mode_runs_selected_and_still_rejects_skips(self):
        runner = Path(__file__).resolve().parents[2] / "apps/web/testing/every-test.js"
        target = Path(__file__).resolve().parents[2] / "apps/web/write.test.js"
        run = subprocess.run(["node", runner, "--subset", target], capture_output=True, text=True, check=False)
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        with tempfile.TemporaryDirectory() as folder:
            skipped = Path(folder) / "skip.test.js"
            skipped.write_text("import {test} from 'node:test';\ntest('s', t => { t.skip('nope'); });\n")
            bad = subprocess.run(["node", runner, "--subset", skipped], capture_output=True, text=True, check=False)
            self.assertEqual(bad.returncode, 1, bad.stdout + bad.stderr)
            self.assertIn("- s: nope", bad.stderr)


if __name__ == "__main__":
    unittest.main()
