#!/usr/bin/env python3
"""Safety, failure/interruption, image-wiring, and full-audit invariant tests (CL-847)."""

import json
import os
from pathlib import Path
from shlex import quote
import subprocess
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import service_gates_audit as audit
from service_gates_audit_io import retire_old_receipts
from service_gates_trash import make_fixture_dir
from test_service_gates_audit import BASE_IMAGE_ID, MOUNT_TOPS, flip_one_byte, populate_fixture, stub_toolchain

SCRIPTS = Path(__file__).resolve().parent
LOCAL = (SCRIPTS / "service-gates.sh").read_text(encoding="utf-8")
REMOTE = (SCRIPTS / "service-gates-remote.sh").read_text(encoding="utf-8")
DOCKERFILE = (SCRIPTS / "service-gates-rust.Dockerfile").read_text(encoding="utf-8")
CHECK_SH = (SCRIPTS / "check.sh").read_text(encoding="utf-8")
CHECK_QUALITY_SH = (SCRIPTS / "check-quality.sh").read_text(encoding="utf-8")

ENSURE_IMAGE_STUB = r"""
set -euo pipefail
root={root} lane={lane} work={work} run=r1
built=false
ensure_image() {{ echo "ensure_image:$1"; }}
timeout() {{
    while [[ $1 != docker ]]; do shift; done
    shift
    if [[ $1 == image && $2 == inspect && $3 == --format ]]; then
        echo {image_id}
        return 0
    fi
    if [[ $1 == image && $2 == inspect ]]; then
        [[ {hit} == hit ]] || $built
        return $?
    fi
    if [[ $1 == build ]]; then
        built=true
        ctx=${{@: -1}}
        ls -A "$ctx" | sort | tr '\n' ','
        printf '\nbuild:%s\n' "$*"
        return 0
    fi
    return 99
}}
{func}
ensure_rust_image
echo "tag=$rust_image id=$rust_image_id tc=$rust_toolchain"
"""


def extract_shell_function(source: str, name: str) -> str:
    start = source.index(f"\n{name}() {{\n") + 1
    return source[start:source.index("\n}\n", start) + 3]


class AuditReceiptSafetyTests(unittest.TestCase):
    def _build_lane_inputs(self) -> dict:
        return audit.build_inputs(
            scope="linux-gate-clippy", root=self.root, flags=["--clippy-assembled"], environ={},
            cargo_home=self.cargo_home, mount_tops=MOUNT_TOPS,
            toolchain_override=stub_toolchain(self.root, self.cargo_home),
        )

    def setUp(self):
        self.root, self.cargo_home, self.receipt_dir = populate_fixture(self, "cl847-safety-")
        self.inputs = self._build_lane_inputs()
        self.key = audit.compute_receipt_key(self.inputs)

    def write_raw_receipt(self, content: bytes) -> Path:
        self.receipt_dir.mkdir(parents=True, exist_ok=True)
        path = self.receipt_dir / f"{self.key}.json"
        path.write_bytes(content)
        return path

    def test_corrupt_pending_tampered_and_oversized_receipts_never_accepted(self):
        valid = {
            "schema_version": 1, "status": "passed", "scope": "linux-gate-clippy",
            "receipt_key": self.key, "inputs": self.inputs,
            "run_id": "r1", "recorded_at_utc": "2026-12-25T00:00:00Z",
        }
        cases = {
            "pending_status": json.dumps({**valid, "status": "pending"}).encode(),
            "missing_status": json.dumps({k: v for k, v in valid.items() if k != "status"}).encode(),
            "bool_schema": json.dumps({**valid, "schema_version": True}).encode(),
            "wrong_schema": json.dumps({**valid, "schema_version": 2}).encode(),
            "mismatched_key": json.dumps({**valid, "receipt_key": "0" * 64}).encode(),
            "tampered_inputs": json.dumps({**valid, "inputs": {**self.inputs, "flags": []}}).encode(),
            "truncated_json": b'{"schema_version":1,"status":"passed"',
            "duplicate_keys": ('{"status":"failed","status":"passed","schema_version":1,'
                               f'"scope":"linux-gate-clippy","receipt_key":"{self.key}"}}').encode(),
            "array_root": b"[]\n",
            "oversized": b" " * 70000,
        }
        for label, raw in cases.items():
            with self.subTest(case=label):
                self.write_raw_receipt(raw)
                self.assertIsNone(audit.verify_receipt(self.receipt_dir, "linux-gate-clippy", self.inputs))

    def test_symlink_and_hardlink_receipts_and_dirs_rejected(self):
        recorded = audit.record_receipt(self.receipt_dir, "linux-gate-clippy", self.inputs,
                                        expected_key=self.key, run_id="r1")
        self.assertIsNotNone(recorded)
        receipt_path = recorded[0]
        (self.receipt_dir / "hardlink-copy.json").hardlink_to(receipt_path)
        self.assertIsNone(audit.verify_receipt(self.receipt_dir, "linux-gate-clippy", self.inputs))
        with self.assertRaises(ValueError):
            audit.record_receipt(self.receipt_dir, "linux-gate-clippy", self.inputs, expected_key=self.key, run_id="r2")
        base = make_fixture_dir(self, "cl847-link-")
        link_dir = base / "receipts"
        link_dir.mkdir()
        real = base / "real.json"
        real.write_bytes(receipt_path.read_bytes())
        (link_dir / f"{self.key}.json").symlink_to(real)
        self.assertIsNone(audit.verify_receipt(link_dir, "linux-gate-clippy", self.inputs))
        with self.assertRaises(ValueError):
            audit.record_receipt(link_dir, "linux-gate-clippy", self.inputs, expected_key=self.key, run_id="r2")
        dir_link = base / "dir-link"
        dir_link.symlink_to(self.receipt_dir)
        self.assertIsNone(audit.verify_receipt(dir_link, "linux-gate-clippy", self.inputs))

    def test_mid_audit_mutation_refuses_to_write_receipt(self):
        target = self.root / "server/crates/demo/src/lib.rs"
        original = flip_one_byte(target)
        try:
            result = audit.record_receipt(self.receipt_dir, "linux-gate-clippy", self._build_lane_inputs(),
                                          expected_key=self.key, run_id="r1")
            self.assertIsNone(result)
            self.assertFalse(self.receipt_dir.exists())
        finally:
            target.write_bytes(original)

    def test_retention_moves_old_receipts_to_trash_without_touching_toolchain_cache(self):
        self.receipt_dir.mkdir(parents=True, exist_ok=True)
        trash = self.receipt_dir.parent / "trash"
        (self.receipt_dir / ("toolchain-" + "a" * 64 + ".json")).write_text("{}\n", encoding="utf-8")
        for idx in range(5):
            path = self.receipt_dir / f"{idx:064x}.json"
            path.write_text("{}\n", encoding="utf-8")
            os.utime(path, (1000 + idx, 1000 + idx))
        self.assertEqual(retire_old_receipts(self.receipt_dir, trash, keep=2), 3)
        self.assertEqual(sorted(p.name for p in self.receipt_dir.iterdir()),
                         [f"{3:064x}.json", f"{4:064x}.json", "toolchain-" + "a" * 64 + ".json"])
        self.assertEqual(sorted(p.name for p in trash.iterdir()),
                         [f"{0:064x}.json", f"{1:064x}.json", f"{2:064x}.json"])


class GateWrapperAndInvariantTests(unittest.TestCase):
    def setUp(self):
        self.fixture = make_fixture_dir(self, "cl847-wrapper-")
        self.root = self.lane = self.fixture / "gates"
        for rel in ("server/scripts", "cargo", "runs/r1", ".Trash/r1"):
            (self.root / rel).mkdir(parents=True, exist_ok=True)
        for name in ("service_gates_audit.py", "service_gates_audit_io.py"):
            (self.root / "server/scripts" / name).write_text((SCRIPTS / name).read_text(encoding="utf-8"), encoding="utf-8")
        (self.root / "server/rust-toolchain.toml").write_text(
            '[toolchain]\nchannel = "1.96.0"\ncomponents = ["clippy", "rustfmt"]\n', encoding="utf-8",
        )
        (self.root / "server/scripts/service-gates-rust.Dockerfile").write_text(DOCKERFILE, encoding="utf-8")
        (self.root / "server/src.rs").write_text("pub fn a() {}\n", encoding="utf-8")
        (self.root / "quality").mkdir()
        (self.root / "quality/baseline.toml").write_text("entries = []\n", encoding="utf-8")
        self.probe_cache = self.root / "audit-receipts"
        self.probe_cache.mkdir(parents=True)
        (self.probe_cache / f"toolchain-{'a' * 64}.json").write_text(json.dumps({
            "schema_version": 1, "image_id": BASE_IMAGE_ID,
            "rustc_vv": "rustc 1.96.0", "cargo_v": "cargo 1.96.0",
            "clippy_v": "clippy 1.96.0", "clippy_driver_vv": "driver 1.96.0",
        }), encoding="utf-8")

    def invoke_run_gate_quality(self, role: str, check_body: str, *, strict: str = "false"):
        func = extract_shell_function(REMOTE, "run_gate_quality")
        script = f"""
set -euo pipefail
root={quote(str(self.root))} lane={quote(str(self.lane))} run=r1 role={quote(role)}
rust_image=checklist-service-gates-rust:1.96.0-000000000000 rust_image_id={quote(BASE_IMAGE_ID)}
CHECKLIST_GATE_STRICT={quote(strict)}
mount_tops=quality
check_gate_quality() {{ {check_body}; }}
{func}
run_gate_quality
"""
        return subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=20)

    def _run_ensure_rust_image(self, hit: str):
        script = ENSURE_IMAGE_STUB.format(
            root=quote(str(self.root)), lane=quote(str(self.lane)),
            work=quote(str(self.root / "runs/r1")), image_id=quote(BASE_IMAGE_ID),
            hit=quote(hit), func=extract_shell_function(REMOTE, "ensure_rust_image"),
        )
        return subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=20)

    def test_run_gate_quality_reuses_passed_rejects_failed_or_interrupted_and_keeps_linux_audit_full(self):
        failed = self.invoke_run_gate_quality("build", "echo ran-fail; return 1")
        self.assertEqual(failed.returncode, 1)
        self.assertEqual([p.name for p in self.probe_cache.glob("*.json") if not p.name.startswith("toolchain-")], [])
        (self.probe_cache / ".receipt-leftover.tmp").write_text("partial", encoding="utf-8")
        interrupted = self.invoke_run_gate_quality("build", 'echo ran-term; kill -TERM "$$"')
        self.assertNotEqual(interrupted.returncode, 0)
        self.assertEqual([p.name for p in self.probe_cache.glob("*.json") if not p.name.startswith("toolchain-")], [])
        first = self.invoke_run_gate_quality("build", "echo ran-pass")
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertIn("Recorded passed Linux quality audit receipt", first.stdout)
        second = self.invoke_run_gate_quality("single", "echo should-not-run")
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertNotIn("should-not-run", second.stdout)
        self.assertIn("Reusing passed Linux quality audit receipt", second.stdout)
        for strict in ("false", "true"):
            with self.subTest(strict=strict):
                full = self.invoke_run_gate_quality("audit", "echo ran-linux-audit", strict=strict)
                self.assertEqual(full.returncode, 0, full.stderr)
                self.assertIn("ran-linux-audit", full.stdout)
                self.assertIn("receipt reuse disabled for --linux-audit", full.stdout)

    def test_ensure_rust_image_builds_once_with_tiny_context_and_disables_runtime_downloads(self):
        base_tag = audit.compute_rust_image_tag(
            BASE_IMAGE_ID, self.root / "server/scripts/service-gates-rust.Dockerfile",
            self.root / "server/rust-toolchain.toml",
        )
        self.assertTrue(base_tag.startswith("checklist-service-gates-rust:1.96.0-"))
        self.assertNotEqual(base_tag, audit.compute_rust_image_tag(
            "sha256:" + "b" * 64, self.root / "server/scripts/service-gates-rust.Dockerfile",
            self.root / "server/rust-toolchain.toml",
        ))
        (self.root / "server/target").mkdir(parents=True, exist_ok=True)
        (self.root / "server/target/huge.bin").write_text("never-in-docker-context", encoding="utf-8")
        for hit in ("miss", "hit"):
            with self.subTest(mode=hit):
                res = self._run_ensure_rust_image(hit)
                self.assertEqual(res.returncode, 0, res.stderr)
                self.assertIn(f"tag={base_tag} id={BASE_IMAGE_ID} tc=1.96.0", res.stdout)
                if hit == "miss":
                    self.assertIn("Dockerfile,rust-toolchain.toml,", res.stdout)
                    self.assertIn("--pull=false", res.stdout)
                    self.assertFalse((self.root / "runs/r1/rust-image-ctx").exists())
                    self.assertTrue((self.root / ".Trash/r1/rust-image-ctx").is_dir())
                else:
                    self.assertNotIn("build:", res.stdout)

    def test_caller_wrapper_reuses_and_skips_linux_audit_and_full_audit_invariants_hold(self):
        caller_block = LOCAL[LOCAL.index("if [[ $selection != --linux-audit ]]; then\n    caller_receipt_dir"):
                             LOCAL.index('\necho "Nalgrove gate run')]
        self.assertIn("scripts/service_gates_audit.py verify", caller_block)
        self.assertIn("scripts/service_gates_audit.py record", caller_block)
        self.assertIn("rustup component add", DOCKERFILE)
        self.assertIn("clippy rustfmt", DOCKERFILE)
        self.assertIn("RUSTUP_DIST_SERVER=http://127.0.0.1:1", DOCKERFILE)
        self.assertIn("setpriv --reuid 65534", DOCKERFILE)
        self.assertEqual(REMOTE.count("RUSTUP_DIST_SERVER=http://127.0.0.1:1"), 3)
        self.assertEqual(REMOTE.count("RUSTUP_UPDATE_ROOT=http://127.0.0.1:1"), 3)
        self.assertIn('"audit-receipts"', REMOTE)
        self.assertIn("./scripts/check-quality.sh --strict-clippy", CHECK_SH)
        self.assertNotIn("service_gates_audit", CHECK_QUALITY_SH)
        self.assertNotIn("audit-receipts", CHECK_QUALITY_SH)
        for hook in (Path("/shared/githooks/_dispatch"), Path("/shared/hooks/lib/stopgate.py")):
            if hook.is_file():
                text = hook.read_text(encoding="utf-8")
                self.assertNotIn("service_gates_audit", text)
                self.assertNotIn("audit-receipts", text)


if __name__ == "__main__":
    unittest.main()
