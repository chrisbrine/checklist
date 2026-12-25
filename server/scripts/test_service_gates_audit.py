#!/usr/bin/env python3
"""Automated tests for fail-closed audit receipt keying and 1-byte invalidation (CL-847)."""

import io
import os
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import service_gates_audit as audit
from service_gates_trash import make_fixture_dir

BASE_IMAGE_ID = "sha256:" + "a" * 64
ALT_IMAGE_ID = "sha256:" + "a" * 63 + "b"
MOUNT_TOPS = ["Packages", "Package.resolved", "Package.swift", "Sources", "Tests", "apps", "contracts", "docs", "quality"]

FIXTURE_FILES = {
    "server/Cargo.toml": '[workspace]\nmembers = ["crates/demo"]\n',
    "server/Cargo.lock": 'version = 4\n',
    "server/clippy.toml": 'cognitive-complexity-threshold = 15\n',
    "server/rust-toolchain.toml": '[toolchain]\nchannel = "1.96.0"\nprofile = "minimal"\ncomponents = ["clippy", "rustfmt"]\n',
    "server/crates/demo/Cargo.toml": '[package]\nname = "demo"\n',
    "server/crates/demo/Cargo.toml.in": '[package]\nname = "demo"\n',
    "server/crates/demo/src/lib.rs": 'pub fn ok() -> usize { 1 }\n',
    "server/crates/demo/migrations/001_init.sql": 'SELECT 1;\n',
    "server/crates/checklist-quality/src/lib.rs": 'pub fn audit() {}\n',
    "server/crates/checklist-quality-compiler/src/lib.rs": 'pub fn clippy() {}\n',
    "server/crates/checklist-quality-sql/src/lib.rs": 'pub fn sql() {}\n',
    "server/sql/catalog.json": '{"version":1,"statements":[]}\n',
    "server/sql/function_statements.sql": '-- functions\n',
    "server/sql/plan-allowlist.toml": 'entries = []\n',
    "server/scripts/check-quality.sh": '#!/bin/sh\nexit 0\n',
    "server/scripts/service_gates_audit.py": '# audit helper\n',
    "server/scripts/service_gates_audit_io.py": '# audit io helper\n',
    "server/scripts/service-gates-remote.sh": '# remote runner\n',
    "server/scripts/service-gates-rust.Dockerfile": 'FROM rust:1.96.0-bookworm\n',
    "docs/server/architecture.md": '<!-- quality-crate-map -->\n<!-- /quality-crate-map -->\n',
    "quality/baseline.toml": 'entries = []\n',
    "quality/exceptions.toml": 'entries = []\n',
    "quality/legacy-swift.sha256": "0" * 64 + "\n",
    "quality/moves/a.toml": 'moves = []\n',
    "quality/crates.d/a.toml": '[crates]\n',
    "apps/macos/Package.swift": '// swift-tools-version: 6.0\n',
    "apps/macos/Sources/App/A.swift": 'let app = 1\n',
    "apps/macos/Tests/AppTests/T.swift": 'let test = 1\n',
    "apps/macos/Extra/B.swift": 'let extra = 2\n',
    "Sources/A.swift": 'let legacy = 1\n',
    "Tests/T.swift": 'let legacyTest = 1\n',
    "Packages/ChecklistShared/S.swift": 'let shared = 1\n',
    "Package.swift": '// legacy\n',
    "Package.resolved": '{"version":2}\n',
    "contracts/schema.json": '{"type":"object"}\n',
}

AUDITED_SAMPLE_PATHS = (
    "server/crates/demo/src/lib.rs", "server/Cargo.toml", "server/Cargo.lock",
    "server/crates/demo/Cargo.toml.in", "server/clippy.toml", "server/sql/catalog.json",
    "server/sql/function_statements.sql", "server/sql/plan-allowlist.toml",
    "server/crates/demo/migrations/001_init.sql", "docs/server/architecture.md",
    "quality/baseline.toml", "quality/exceptions.toml", "quality/legacy-swift.sha256",
    "quality/moves/a.toml", "quality/crates.d/a.toml", "apps/macos/Package.swift",
    "apps/macos/Sources/App/A.swift", "apps/macos/Tests/AppTests/T.swift",
    "apps/macos/Extra/B.swift", "Sources/A.swift", "Package.swift", "Package.resolved",
    "contracts/schema.json",
)

CHECKER_SAMPLE_PATHS = (
    "server/scripts/check-quality.sh", "server/scripts/service_gates_audit.py",
    "server/scripts/service_gates_audit_io.py", "server/scripts/service-gates-remote.sh",
    "server/scripts/service-gates-rust.Dockerfile",
    "server/crates/checklist-quality/src/lib.rs",
    "server/crates/checklist-quality-compiler/src/lib.rs",
    "server/crates/checklist-quality-sql/src/lib.rs",
)


def populate_fixture(case, prefix: str = "cl847-audit-"):
    base = make_fixture_dir(case, prefix)
    root, cargo_home, receipt_dir = base / "repo", base / "cargo", base / "receipts"
    for rel, content in FIXTURE_FILES.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
    (root / "server/target/debug").mkdir(parents=True, exist_ok=True)
    (root / "server/target/debug/ignored.rlib").write_bytes(b"build-output")
    cargo_home.mkdir(parents=True, exist_ok=True)
    (cargo_home / "config.toml").write_text("[build]\njobs = 8\n", encoding="utf-8")
    return root, cargo_home, receipt_dir


def stub_toolchain(root: Path, cargo_home: Path, *, image_id: str = BASE_IMAGE_ID, rustc: str = "rustc 1.96.0",
                   clippy: str = "clippy 0.1.96") -> dict:
    return {
        "image_id": image_id, "rustc_vv": rustc, "cargo_v": "cargo 1.96.0",
        "clippy_v": clippy, "clippy_driver_vv": clippy,
        "rust_toolchain_toml_sha256": audit.hash_optional_file(root / "server/rust-toolchain.toml"),
        "cargo_home_config_toml_sha256": audit.hash_optional_file(cargo_home / "config.toml"),
        "cargo_home_config_sha256": audit.hash_optional_file(cargo_home / "config"),
    }


def flip_one_byte(path: Path) -> bytes:
    original = path.read_bytes()
    path.write_bytes(bytes([original[0] ^ 0x01]) + original[1:])
    return original


class AuditReceiptInvalidationTests(unittest.TestCase):
    def setUp(self):
        self.root, self.cargo_home, self.receipt_dir = populate_fixture(self)

    def make_inputs(self, scope: str = "linux-gate-clippy", *, flags=None, environ=None, audit_digest=None,
                    toolchain=None, mount_tops=None):
        used_flags = list(flags) if flags is not None else (
            ["--source-only"] if scope == "source-only" else ["--clippy-assembled"]
        )
        tops = list(MOUNT_TOPS) if mount_tops is None else list(mount_tops)
        tc = toolchain if toolchain is not None else stub_toolchain(self.root, self.cargo_home)
        return audit.build_inputs(
            scope=scope, root=self.root, flags=used_flags, environ=dict(environ or {}),
            cargo_home=self.cargo_home, mount_tops=tops, audit_digest=audit_digest, toolchain_override=tc,
        )

    def record_both_scopes(self):
        caller = self.make_inputs("source-only", audit_digest="d" * 64)
        lane = self.make_inputs("linux-gate-clippy")
        c_rec = audit.record_receipt(self.receipt_dir, "source-only", caller, expected_key=None, run_id="r1")
        l_rec = audit.record_receipt(self.receipt_dir, "linux-gate-clippy", lane, expected_key=None, run_id="r1")
        self.assertIsNotNone(c_rec)
        self.assertIsNotNone(l_rec)
        return caller, lane, c_rec, l_rec

    def test_happy_path_cli_log_and_cross_scope_isolation(self):
        caller, lane, c_rec, l_rec = self.record_both_scopes()
        self.assertEqual(audit.verify_receipt(self.receipt_dir, "source-only", caller), c_rec)
        self.assertEqual(audit.verify_receipt(self.receipt_dir, "linux-gate-clippy", lane), l_rec)
        self.assertIsNone(audit.verify_receipt(self.receipt_dir, "linux-gate-clippy", caller))
        self.assertIsNone(audit.verify_receipt(self.receipt_dir, "source-only", lane))
        (self.root / "server/target/debug/ignored.rlib").write_bytes(b"different-output")
        self.assertEqual(audit.verify_receipt(self.receipt_dir, "linux-gate-clippy", lane), l_rec)
        out = io.StringIO()
        with patch.dict(os.environ, {}, clear=True), patch.object(audit, "lane_toolchain", return_value=lane["toolchain"]), patch("sys.stdout", out):
            code = audit.main([
                "verify", "--scope", "linux-gate-clippy", "--root", str(self.root),
                "--receipt-dir", str(self.receipt_dir), "--cargo-home", str(self.cargo_home),
                "--rust-image", "img", "--rust-image-id", BASE_IMAGE_ID, "--flag=--clippy-assembled",
                *[arg for top in MOUNT_TOPS for arg in ("--mount-top", top)],
            ])
        self.assertEqual(code, 0)
        self.assertIn(f"Reusing passed Linux quality audit receipt {l_rec[0]}", out.getvalue())
        self.assertIn(f"(key {l_rec[1]}, receipt SHA-256 {l_rec[2]}).", out.getvalue())

    def _assert_file_flip_invalidates(self, rel: str):
        target = self.root / rel
        original = flip_one_byte(target)
        try:
            self.assertIsNone(audit.verify_receipt(self.receipt_dir, "linux-gate-clippy", self.make_inputs()))
            if rel != "contracts/schema.json":
                self.assertIsNone(audit.verify_receipt(
                    self.receipt_dir, "source-only", self.make_inputs("source-only", audit_digest="d" * 64),
                ))
        finally:
            target.write_bytes(original)
        self.assertIsNotNone(audit.verify_receipt(self.receipt_dir, "linux-gate-clippy", self.make_inputs()))

    def test_one_byte_change_in_any_audited_file_forces_full_audit(self):
        self.record_both_scopes()
        for rel in AUDITED_SAMPLE_PATHS:
            with self.subTest(path=rel):
                self._assert_file_flip_invalidates(rel)
        (self.root / "server/crates/demo/src/untracked.rs").write_bytes(b" ")
        self.assertIsNone(audit.verify_receipt(self.receipt_dir, "linux-gate-clippy", self.make_inputs()))
        self.assertIsNone(audit.verify_receipt(
            self.receipt_dir, "source-only", self.make_inputs("source-only", audit_digest="d" * 64),
        ))

    def test_one_byte_change_in_checker_forces_full_audit(self):
        _, baseline, _, _ = self.record_both_scopes()
        for rel in CHECKER_SAMPLE_PATHS:
            with self.subTest(checker=rel):
                target = self.root / rel
                original = flip_one_byte(target)
                try:
                    mutated = self.make_inputs()
                    self.assertNotEqual(mutated["checker_sha256"], baseline["checker_sha256"])
                    self.assertIsNone(audit.verify_receipt(self.receipt_dir, "linux-gate-clippy", mutated))
                finally:
                    target.write_bytes(original)

    def test_one_byte_change_in_toolchain_forces_full_audit(self):
        self.record_both_scopes()
        for target in (self.root / "server/rust-toolchain.toml", self.cargo_home / "config.toml"):
            original = flip_one_byte(target)
            try:
                self.assertIsNone(audit.verify_receipt(self.receipt_dir, "linux-gate-clippy", self.make_inputs()))
            finally:
                target.write_bytes(original)
        for label, tc in (
            ("image_id", stub_toolchain(self.root, self.cargo_home, image_id=ALT_IMAGE_ID)),
            ("rustc_vv", stub_toolchain(self.root, self.cargo_home, rustc="rustc 1.96.1")),
            ("clippy_vv", stub_toolchain(self.root, self.cargo_home, clippy="clippy 0.1.97")),
        ):
            with self.subTest(toolchain=label):
                self.assertIsNone(audit.verify_receipt(
                    self.receipt_dir, "linux-gate-clippy", self.make_inputs(toolchain=tc),
                ))

    def test_one_byte_change_in_flags_or_env_forces_full_audit(self):
        self.record_both_scopes()
        cases = (
            ("strict_flag", "linux-gate-clippy", ["--clippy-assembled", "--strict-clippy"], {}, None),
            ("strict_env", "linux-gate-clippy", ["--clippy-assembled"], {"CHECKLIST_GATE_STRICT": "true"}, None),
            ("rustflags", "linux-gate-clippy", ["--clippy-assembled"], {"RUSTFLAGS": "-Dwarnings"}, None),
            ("encoded_rustflags", "linux-gate-clippy", ["--clippy-assembled"], {"CARGO_ENCODED_RUSTFLAGS": "x"}, None),
            ("rustup_toolchain", "linux-gate-clippy", ["--clippy-assembled"], {"RUSTUP_TOOLCHAIN": "1.96.0"}, None),
            ("quality_env", "linux-gate-clippy", ["--clippy-assembled"], {"CHECKLIST_QUALITY_EXTRA": "1"}, None),
            ("target_rustflags", "linux-gate-clippy", ["--clippy-assembled"],
             {"CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS": "-Copt-level=1"}, None),
            ("audit_digest", "source-only", ["--source-only"], {}, "d" * 63 + "e"),
        )
        for label, scope, flags, environ, digest_arg in cases:
            with self.subTest(case=label):
                inputs = self.make_inputs(scope, flags=flags, environ=environ, audit_digest=digest_arg)
                self.assertIsNone(audit.verify_receipt(self.receipt_dir, scope, inputs))

    def test_lane_toolchain_probe_caches_once_per_image_id(self):
        calls = []

        def fake_run(cmd, **_kwargs):
            calls.append(cmd)
            return subprocess.CompletedProcess(cmd, 0, stdout="rustc 1.96\0cargo 1.96\0clippy 1.96\0driver 1.96")

        with patch.object(subprocess, "run", side_effect=fake_run):
            first = audit.lane_toolchain(self.root, self.cargo_home, self.receipt_dir, "img:1", BASE_IMAGE_ID)
            second = audit.lane_toolchain(self.root, self.cargo_home, self.receipt_dir, "img:1", BASE_IMAGE_ID)
            third = audit.lane_toolchain(self.root, self.cargo_home, self.receipt_dir, "img:2", ALT_IMAGE_ID)
        self.assertEqual(first, second)
        self.assertNotEqual(first["image_id"], third["image_id"])
        self.assertEqual(len(calls), 2)
        self.assertIn("--network", calls[0])
        self.assertIn("none", calls[0])
        self.assertIn("RUSTUP_DIST_SERVER=http://127.0.0.1:1", calls[0])


if __name__ == "__main__":
    unittest.main()
