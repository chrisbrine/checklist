"""Check Cargo invalidation when the cached Linux workspace syncs SQLx metadata."""

import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tomllib
import unittest

from service_gates_trash import make_fixture_dir


SCRIPTS = Path(__file__).resolve().parent
CRATES_DIR = SCRIPTS.parent / "crates"
METADATA = f"query-{'a' * 64}.json"
QUERY_MACRO = re.compile(r"\bquery(?:_as|_scalar|_file|_unchecked)*\s*!\s*[\(\[\{]")
RUST_NON_CODE = re.compile(
    r"//[^\n]*"
    r"|/\*"
    r'|(?<![A-Za-z0-9_])[bc]?r(#*)"'
    r'|"[^"\\]*(?:\\.[^"\\]*)*(?:"|\\?\Z)'
    r"|'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\\n])'",
    re.DOTALL,
)
UNCLOSED_QUOTE_TIMEOUT_S = 5.0
UNCLOSED_QUOTE_PROBE = """
import importlib.util, json, os, sys, time
subject = sys.argv[1]
sys.path.insert(0, os.path.dirname(subject))
spec = importlib.util.spec_from_file_location("_sqlx_watch_subject", subject)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
payload = json.loads(sys.stdin.read())
results = []
for source in payload["cases"]:
    start = time.monotonic()
    stripped = module.strip_rust_comments_and_literals(source)
    results.append({"elapsed": time.monotonic() - start, "stripped": stripped})
start = time.monotonic()
mixed_stripped = module.strip_rust_comments_and_literals(payload["mixed"])
print(json.dumps({
    "results": results,
    "mixed_elapsed": time.monotonic() - start,
    "mixed_has_query": module.QUERY_MACRO.search(mixed_stripped) is not None,
}))
"""


def _skip_block_comment(source: str, pos: int) -> int:
    depth = 1
    while depth > 0:
        next_open = source.find("/*", pos)
        next_close = source.find("*/", pos)
        if next_close == -1:
            return len(source)
        if next_open != -1 and next_open < next_close:
            depth += 1
            pos = next_open + 2
        else:
            depth -= 1
            pos = next_close + 2
    return pos


def strip_rust_comments_and_literals(source: str) -> str:
    chunks = []
    pos = 0
    while match := RUST_NON_CODE.search(source, pos):
        chunks.append(source[pos:match.start()])
        chunks.append(" ")
        if match.group(0) == "/*":
            pos = _skip_block_comment(source, match.end())
        elif match.group(1) is not None:
            closing = '"' + match.group(1)
            end = source.find(closing, match.end())
            pos = len(source) if end == -1 else end + len(closing)
        else:
            pos = match.end()
    chunks.append(source[pos:])
    return "".join(chunks)


def crate_uses_query_macro(crate: Path) -> bool:
    return any(
        QUERY_MACRO.search(strip_rust_comments_and_literals(file.read_text(encoding="utf-8")))
        for file in crate.rglob("*.rs")
    )


def crate_tracks_sqlx(crate: Path) -> bool:
    package = tomllib.loads((crate / "Cargo.toml").read_text(encoding="utf-8"))["package"]
    build_spec = package.get("build", "build.rs")
    if build_spec is False:
        return False
    build = crate / ("build.rs" if build_spec is True else build_spec)
    return build.is_file() and "cargo:rerun-if-changed=../../.sqlx" in build.read_text(encoding="utf-8")


def watcher_mismatches(crates_dir: Path) -> list[tuple[str, bool, bool]]:
    mismatches = []
    for crate in sorted(crates_dir.iterdir()):
        if not (crate / "Cargo.toml").is_file():
            continue
        macro_queries = crate_uses_query_macro(crate)
        watcher = crate_tracks_sqlx(crate)
        if macro_queries != watcher:
            mismatches.append((crate.name, macro_queries, watcher))
    return mismatches


class SqlxWatcherTests(unittest.TestCase):
    def test_macro_crates_track_offline_inputs(self):
        for crate in sorted(CRATES_DIR.iterdir()):
            if not (crate / "Cargo.toml").is_file():
                continue
            with self.subTest(crate=crate.name):
                self.assertEqual(crate_uses_query_macro(crate), crate_tracks_sqlx(crate))

    def test_strip_rust_comments_and_literals_ignores_fixture_text_and_keeps_code(self):
        non_code_only = "\n".join([
            '// sqlx::query!("SELECT 1")',
            '/* outer /* inner " */ sqlx::query_scalar!("SELECT 2") */',
            'const A: &str = "sqlx::query!(\\"SELECT 3\\")";',
            'const B: &str = r#"let _ = query_as_unchecked!(Row, "SELECT 4");"#;',
            'const C: &str = r##"let _ = query_file_as_unchecked!(Row, "q.sql"); "# still str"##;',
            'const D: &[u8] = br#"sqlx::query_unchecked!("SELECT 5")"#;',
            'const E: &core::ffi::CStr = cr#"sqlx::query_file!("q.sql")"#;',
        ])
        self.assertIsNone(QUERY_MACRO.search(strip_rust_comments_and_literals(non_code_only)))

        real_code_cases = [
            "fn f<'a>(_s: &'a str) { let _ = '\"'; let _ = sqlx::query!(\"SELECT 1\"); }",
            'fn f() { let _ = b\'"\'; let _ = \'\\\'\'; let _ = r"\\"; sqlx::query_scalar!{"SELECT 1"}; }',
            'fn f() { let _ = "https://example.com"; /* /* " */ */ query_as!(Row, "SELECT 1"); }',
        ]
        for snippet in real_code_cases:
            with self.subTest(snippet=snippet):
                self.assertIsNotNone(QUERY_MACRO.search(strip_rust_comments_and_literals(snippet)))

    def test_unclosed_quote_strips_linearly_within_one_second(self):
        prefix = 'const S: &str = "'
        cases = [
            prefix + "a" * 20_000,
            prefix + '\\"' * 10_000,
            prefix + "\\\\" * 10_000,
            prefix + "a" * 20_000 + "\\",
        ]
        mixed = 'fn q() { sqlx::query!("SELECT 1"); let _ = "' + "a" * 20_000
        payload = json.dumps({"cases": cases, "mixed": mixed})
        try:
            run = subprocess.run(
                [sys.executable, "-B", "-c", UNCLOSED_QUOTE_PROBE, str(Path(__file__).resolve())],
                input=payload, capture_output=True, text=True, timeout=UNCLOSED_QUOTE_TIMEOUT_S,
            )
        except subprocess.TimeoutExpired:
            self.fail(
                f"strip_rust_comments_and_literals timed out after {UNCLOSED_QUOTE_TIMEOUT_S}s "
                "on an unclosed quote"
            )
        self.assertEqual(run.returncode, 0, run.stderr)
        report = json.loads(run.stdout)
        for source, entry in zip(cases, report["results"], strict=True):
            with self.subTest(length=len(source), sample=source[:24]):
                self.assertLess(entry["elapsed"], 1.0)
                self.assertEqual(entry["stripped"], "const S: &str =  ")
        self.assertLess(report["mixed_elapsed"], 1.0)
        self.assertTrue(report["mixed_has_query"])

    def test_fixture_crate_requires_watcher_for_real_macro_but_not_string_fixture(self):
        root = make_fixture_dir(self, "checklist-sqlx-watch-")
        (root / "scripts").mkdir()
        shutil.copyfile(SCRIPTS / "watch-sqlx.rs", root / "scripts" / "watch-sqlx.rs")
        crates = root / "crates"

        fixture_only = crates / "fixture-only"
        (fixture_only / "src").mkdir(parents=True)
        (fixture_only / "Cargo.toml").write_text('[package]\nname = "fixture-only"\nversion = "1.0.0"\n')
        (fixture_only / "src" / "tests.rs").write_text(
            'const FIXTURE: &str = r#"\n'
            'let _ = query_as_unchecked!(Row, "SELECT 5 FROM checklist.messages");\n'
            'let _ = dbx::query_unchecked!("SELECT 6 FROM checklist.commands");\n'
            '"#;\n'
        )
        self.assertEqual(watcher_mismatches(crates), [])

        unwatched = crates / "unwatched-macro"
        (unwatched / "src").mkdir(parents=True)
        manifest = '[package]\nname = "unwatched-macro"\nversion = "1.0.0"\n'
        (unwatched / "Cargo.toml").write_text(manifest)
        (unwatched / "src" / "lib.rs").write_text('pub fn q() { let _ = sqlx::query!("SELECT 1"); }\n')
        self.assertEqual(watcher_mismatches(crates), [("unwatched-macro", True, False)])

        (unwatched / "Cargo.toml").write_text(manifest + 'build = "../../scripts/watch-sqlx.rs"\n')
        self.assertEqual(watcher_mismatches(crates), [])

        (fixture_only / "Cargo.toml").write_text(
            '[package]\nname = "fixture-only"\nversion = "1.0.0"\nbuild = "../../scripts/watch-sqlx.rs"\n'
        )
        self.assertEqual(watcher_mismatches(crates), [("fixture-only", False, True)])

    def test_add_edit_delete_and_retry_preserve_warm_unaffected_crates(self):
        fixture = make_fixture_dir(self, "checklist-sqlx-watch-")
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
