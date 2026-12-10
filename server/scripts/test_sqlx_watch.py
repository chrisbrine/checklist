"""Check Cargo invalidation when the cached Linux workspace syncs SQLx metadata."""

import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import tempfile
import tomllib
import unittest


SCRIPTS = Path(__file__).resolve().parent
METADATA = f"query-{'a' * 64}.json"
QUERY_MACRO = re.compile(r"\bquery(?:_as|_scalar|_file|_unchecked)*\s*!\s*\(")


class SqlxWatcherTests(unittest.TestCase):
    def test_macro_crates_track_offline_inputs(self):
        for crate in (SCRIPTS.parent / "crates").iterdir():
            if not (crate / "Cargo.toml").is_file():
                continue
            with self.subTest(crate=crate.name):
                macro_queries = any(QUERY_MACRO.search(file.read_text()) for file in crate.rglob("*.rs"))
                package = tomllib.loads((crate / "Cargo.toml").read_text())["package"]
                build = crate / package.get("build", "build.rs")
                watcher = build.is_file() and "cargo:rerun-if-changed=../../.sqlx" in build.read_text()
                self.assertEqual(macro_queries, watcher)

    def test_add_edit_delete_and_retry_preserve_warm_unaffected_crates(self):
        trash = Path.home() / ".Trash"
        trash.mkdir(exist_ok=True)
        fixture = Path(tempfile.mkdtemp(prefix="checklist-sqlx-watch-", dir=Path.home()))
        self.addCleanup(fixture.rename, trash / fixture.name)
        inputs, lane = fixture / "input", fixture / "lane"
        lane.mkdir()
        write_fixture(inputs)
        self.sync(inputs, lane)
        self.assertEqual(build(lane), {"reader": False, "ordinary": False})
        self.assertEqual(build(lane), {"reader": True, "ordinary": True})

        metadata = inputs / ".sqlx" / METADATA
        for data in ("first", "edited"):
            metadata.write_text(data)
            self.sync(inputs, lane)
            self.assertEqual(build(lane), {"reader": False, "ordinary": True})
        metadata.rename(fixture / METADATA)
        self.sync(inputs, lane)
        self.assertEqual(build(lane), {"reader": False, "ordinary": True})

        metadata.write_text("retry")
        failed = self.sync(inputs, lane, env=after_copy_refusal(fixture), check=False)
        self.assertEqual(failed.returncode, 23, failed.stderr)
        self.sync(inputs, lane)
        self.assertEqual(build(lane), {"reader": False, "ordinary": True})

        (inputs / ".sqlx" / "unknown").write_text("metadata from a newer format")
        self.sync(inputs, lane)
        self.assertEqual(build(lane), {"reader": False, "ordinary": False})

    @staticmethod
    def sync(inputs, lane, *, env=None, check=True):
        return subprocess.run(
            ["sh", SCRIPTS / "sync-linux-build-input.sh", lane, inputs],
            capture_output=True, check=check, env=env, timeout=15,
        )


def write_fixture(inputs):
    (inputs / ".sqlx").mkdir(parents=True)
    (inputs / "scripts").mkdir()
    shutil.copyfile(SCRIPTS / "watch-sqlx.rs", inputs / "scripts" / "watch-sqlx.rs")
    (inputs / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\nresolver = "3"\n')
    for name in ("reader", "ordinary"):
        package = inputs / "crates" / name
        (package / "src").mkdir(parents=True)
        manifest = f'[package]\nname = "{name}"\nversion = "1.0.0"\nedition = "2024"\n'
        if name == "reader":
            manifest += 'build = "../../scripts/watch-sqlx.rs"\n'
        (package / "Cargo.toml").write_text(manifest)
        (package / "src" / "lib.rs").write_text("pub const COUNT: usize = 1;\n")
    subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=inputs, check=True, timeout=15)


def build(lane):
    output = subprocess.check_output(
        ["cargo", "build", "--locked", "--offline", "--message-format", "json"], cwd=lane, timeout=45,
    )
    compiled = [json.loads(line) for line in output.splitlines()]
    return {message["target"]["name"]: message["fresh"] for message in compiled
            if message["reason"] == "compiler-artifact" and message["target"]["kind"] == ["lib"]}


def after_copy_refusal(fixture):
    wrapper = fixture / "rsync"
    command = shlex.quote(shutil.which("rsync"))
    wrapper.write_text(f'#!/bin/sh\n{command} "$@" || exit $?\n[ "$1" = "-rlcin" ] || exit 23\n')
    wrapper.chmod(0o700)
    return {**os.environ, "PATH": f"{fixture}:{os.environ['PATH']}"}


if __name__ == "__main__":
    unittest.main()
