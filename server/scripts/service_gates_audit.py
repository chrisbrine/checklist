#!/usr/bin/env python3
"""Fail-closed audit receipt verification, recording, and Rust gate image tags (CL-847)."""

import argparse
from datetime import datetime, timezone
from hashlib import sha256
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
from uuid import uuid4

from service_gates_audit_io import (
    IMAGE_ID_RE,
    canonical_json_bytes,
    compute_rust_image_tag,
    hash_entries,
    hash_optional_file,
    open_directory,
    parse_strict_json,
    parse_toolchain_channel,
    read_regular_file,
    retire_old_receipts,
    walk_tree,
    write_json_atomic,
)

SCHEMA_VERSION = 1
SCOPES = ("source-only", "linux-gate-clippy")
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")

CHECKER_FILES = (
    "server/scripts/check-quality.sh", "server/scripts/service_gates_audit.py",
    "server/scripts/service_gates_audit_io.py", "server/scripts/service-gates-remote.sh",
    "server/scripts/service-gates-rust.Dockerfile", "server/Cargo.toml",
    "server/Cargo.lock", "server/clippy.toml", "server/rust-toolchain.toml",
)
CHECKER_DIRS = (
    "server/crates/checklist-quality",
    "server/crates/checklist-quality-compiler",
    "server/crates/checklist-quality-sql",
)
CALLER_AUDIT_FILES = (
    "docs/server/architecture.md",
    "apps/macos/Package.swift", "apps/macos/Package.resolved",
)
CALLER_AUDIT_DIRS = ("quality",)
EXACT_ENV_KEYS = (
    "CHECKLIST_GATE_STRICT", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_RUSTFLAGS",
    "RUSTUP_TOOLCHAIN", "RUSTC", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER",
    "CARGO_BUILD_RUSTC", "CARGO_BUILD_RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    "CLIPPY_CONF_DIR", "SQLX_OFFLINE",
)
SOURCE_SUFFIXES = (".rs", ".swift", ".sql")


def collect_server_paths(root: Path) -> list[str]:
    """Collect every audited file under server/ excluding target/ and .git/."""
    return walk_tree(root, "server", skip_rel_dirs=frozenset({"server/target", "server/.git"}))


def collect_checker_paths(root: Path) -> list[str]:
    """Collect checker scripts, Dockerfile, Cargo manifests, and quality crate sources."""
    paths = [rel for rel in CHECKER_FILES if (root / rel).exists() or (root / rel).is_symlink()]
    for rel_dir in CHECKER_DIRS:
        paths.extend(walk_tree(root, rel_dir))
    return paths


def collect_audit_input_paths(root: Path, *, scope: str, mount_tops: list[str]) -> list[str]:
    """Collect non-server audited files for caller or remote-lane scope."""
    paths: list[str] = []
    if scope == "linux-gate-clippy":
        for top in sorted(set(mount_tops)):
            if top and top != "server":
                paths.extend(walk_tree(root, top))
        return paths
    paths.extend(rel for rel in CALLER_AUDIT_FILES if (root / rel).exists() or (root / rel).is_symlink())
    for rel_dir in CALLER_AUDIT_DIRS:
        paths.extend(walk_tree(root, rel_dir, skip_dot_dirs=True, skip_dot_files=True))
    paths.extend(walk_tree(root, "apps/desktop/src", skip_dot_dirs=True))
    paths.extend(walk_tree(root, "apps/macos/Bridge", skip_dot_dirs=True))
    paths.extend(walk_tree(root, "apps/macos/Sources", skip_dot_dirs=True))
    paths.extend(walk_tree(root, "apps/macos/Tests", skip_dot_dirs=True))
    paths.extend(walk_tree(root, "apps/macos", skip_rel_dirs=frozenset({"apps/macos/target"}),
                           skip_dot_dirs=True, allowed_suffixes=SOURCE_SUFFIXES))
    return paths


def collect_env(environ: dict[str, str]) -> dict[str, str | None]:
    """Capture every compiler, Cargo, Clippy, and quality environment variable."""
    captured = {key: environ.get(key) for key in EXACT_ENV_KEYS}
    for key in sorted(environ):
        if key.startswith(("CHECKLIST_QUALITY_", "CARGO_PROFILE_")) or (
            key.startswith("CARGO_TARGET_") and key.endswith("_RUSTFLAGS")
        ):
            captured[key] = environ[key]
    return captured


def _cargo_home_configs(cargo_home: Path) -> dict[str, str | None]:
    return {
        "cargo_home_config_toml_sha256": hash_optional_file(cargo_home / "config.toml"),
        "cargo_home_config_sha256": hash_optional_file(cargo_home / "config"),
    }


def _run_tool_text(command: list[str], *, cwd: Path, environ: dict[str, str]) -> str:
    result = subprocess.run(command, cwd=cwd, env=environ, capture_output=True, text=True, timeout=30, check=True)
    return result.stdout.strip()


def caller_toolchain(root: Path, cargo_home: Path, environ: dict[str, str]) -> dict:
    """Probe local rustc/cargo versions and Cargo/toolchain config hashes."""
    server_dir = root / "server"
    rustc_exe = environ.get("RUSTC") or environ.get("CARGO_BUILD_RUSTC") or "rustc"
    return {
        "rustc_vv": _run_tool_text([rustc_exe, "-vV"], cwd=server_dir, environ=environ),
        "cargo_v": _run_tool_text(["cargo", "-V"], cwd=server_dir, environ=environ),
        "platform": f"{platform.system()}-{platform.machine()}",
        "rust_toolchain_toml_sha256": hash_optional_file(server_dir / "rust-toolchain.toml"),
        **_cargo_home_configs(cargo_home),
    }


def _probe_container_toolchain(rust_image: str, rust_image_id: str) -> dict:
    probe_name = f"checklist-gates-probe-{uuid4().hex[:12]}"
    script = 'rustc -vV; printf "\\0"; cargo -V; printf "\\0"; cargo clippy -V; printf "\\0"; clippy-driver -vV'
    cmd = [
        "docker", "run", "--rm", "--pull", "never", "--network", "none",
        "--memory", "256m", "--name", probe_name,
        "-e", "RUSTUP_DIST_SERVER=http://127.0.0.1:1", "-e", "RUSTUP_UPDATE_ROOT=http://127.0.0.1:1",
        rust_image, "sh", "-eu", "-c", script,
    ]
    try:
        result = subprocess.run(cmd, capture_output=True, text=True, timeout=30, check=True)
    except subprocess.TimeoutExpired:
        subprocess.run(["docker", "rm", "-f", probe_name], capture_output=True, timeout=10, check=False)
        raise
    parts = result.stdout.split("\0")
    if len(parts) != 4 or any(not part.strip() for part in parts):
        raise ValueError("Unexpected toolchain probe output from gate container")
    return {
        "schema_version": SCHEMA_VERSION, "image_id": rust_image_id,
        "rustc_vv": parts[0].strip(), "cargo_v": parts[1].strip(),
        "clippy_v": parts[2].strip(), "clippy_driver_vv": parts[3].strip(),
    }


def _valid_probe_cache(data: dict, rust_image_id: str) -> bool:
    if type(data.get("schema_version")) is not int or data["schema_version"] != SCHEMA_VERSION:
        return False
    if data.get("image_id") != rust_image_id:
        return False
    return all(isinstance(data.get(k), str) and bool(data[k].strip())
               for k in ("rustc_vv", "cargo_v", "clippy_v", "clippy_driver_vv"))


def lane_toolchain(root: Path, cargo_home: Path, receipt_dir: Path | None, rust_image: str, rust_image_id: str) -> dict:
    """Return remote gate container toolchain identity, cached once per image ID."""
    match = IMAGE_ID_RE.fullmatch(rust_image_id)
    if not match:
        raise ValueError(f"Invalid rust image ID: {rust_image_id}")
    cache_name = f"toolchain-{match.group(1)}.json"
    probe = None
    if receipt_dir is not None:
        try:
            with open_directory(receipt_dir) as dir_fd:
                candidate = parse_strict_json(read_regular_file(dir_fd, cache_name))
            probe = candidate if _valid_probe_cache(candidate, rust_image_id) else None
        except (OSError, ValueError):
            probe = None
    if probe is None:
        probe = _probe_container_toolchain(rust_image, rust_image_id)
        if receipt_dir is not None:
            write_json_atomic(receipt_dir, cache_name, probe)
    return {
        "image_id": rust_image_id,
        "rustc_vv": probe["rustc_vv"], "cargo_v": probe["cargo_v"],
        "clippy_v": probe["clippy_v"], "clippy_driver_vv": probe["clippy_driver_vv"],
        "rust_toolchain_toml_sha256": hash_optional_file(root / "server/rust-toolchain.toml"),
        **_cargo_home_configs(cargo_home),
    }


def build_inputs(
    *, scope: str, root: Path, flags: list[str], environ: dict[str, str], cargo_home: Path,
    mount_tops: list[str], audit_digest: str | None = None, receipt_dir: Path | None = None,
    rust_image: str | None = None, rust_image_id: str | None = None, toolchain_override: dict | None = None,
) -> dict:
    """Assemble the complete fail-closed input fingerprint dictionary."""
    if scope not in SCOPES:
        raise ValueError(f"Unsupported audit scope: {scope}")
    if toolchain_override is not None:
        toolchain = toolchain_override
    elif scope == "source-only":
        toolchain = caller_toolchain(root, cargo_home, environ)
    elif rust_image and rust_image_id:
        toolchain = lane_toolchain(root, cargo_home, receipt_dir, rust_image, rust_image_id)
    else:
        raise ValueError("linux-gate-clippy scope requires --rust-image and --rust-image-id")
    return {
        "schema_version": SCHEMA_VERSION, "scope": scope,
        "audit_inputs_sha256": hash_entries(root, collect_audit_input_paths(root, scope=scope, mount_tops=mount_tops)),
        "audit_digest_arg": audit_digest,
        "server_sources_sha256": hash_entries(root, collect_server_paths(root)),
        "checker_sha256": hash_entries(root, collect_checker_paths(root)),
        "toolchain": toolchain, "flags": list(flags),
        "env": collect_env(environ), "external_mounts": sorted(set(mount_tops)),
    }


def compute_receipt_key(inputs: dict) -> str:
    """Hash canonical input metadata into the 64-hex receipt key."""
    return sha256(canonical_json_bytes(inputs)).hexdigest()


def verify_receipt(receipt_dir: Path, scope: str, inputs: dict) -> tuple[Path, str, str] | None:
    """Return (path, receipt_key, file_sha256) iff a complete matching passed receipt exists."""
    expected_key = compute_receipt_key(inputs)
    filename = f"{expected_key}.json"
    try:
        with open_directory(receipt_dir) as dir_fd:
            raw = read_regular_file(dir_fd, filename)
        data = parse_strict_json(raw)
    except (OSError, ValueError):
        return None
    valid = (
        type(data.get("schema_version")) is int and data["schema_version"] == SCHEMA_VERSION
        and data.get("status") == "passed" and data.get("scope") == scope
        and data.get("receipt_key") == expected_key and data.get("inputs") == inputs
    )
    return (receipt_dir / filename, expected_key, sha256(raw).hexdigest()) if valid else None


def record_receipt(
    receipt_dir: Path, scope: str, inputs: dict, *,
    expected_key: str | None, run_id: str, trash_dir: Path | None = None,
) -> tuple[Path, str, str] | None:
    """Atomically write a passed audit receipt after verifying inputs did not drift."""
    current_key = compute_receipt_key(inputs)
    if expected_key is not None and (not HEX64_RE.fullmatch(expected_key) or current_key != expected_key):
        return None
    payload = {
        "schema_version": SCHEMA_VERSION, "status": "passed", "scope": scope,
        "receipt_key": current_key, "inputs": inputs, "run_id": run_id,
        "recorded_at_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    }
    raw = write_json_atomic(receipt_dir, f"{current_key}.json", payload)
    retire_old_receipts(receipt_dir, trash_dir)
    return receipt_dir / f"{current_key}.json", current_key, sha256(raw).hexdigest()


def _add_audit_args(parser: argparse.ArgumentParser, *, require_receipt_dir: bool) -> None:
    parser.add_argument("--scope", required=True, choices=SCOPES)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--receipt-dir", required=require_receipt_dir, type=Path)
    parser.add_argument("--cargo-home", type=Path)
    parser.add_argument("--audit-digest")
    parser.add_argument("--rust-image")
    parser.add_argument("--rust-image-id")
    parser.add_argument("--flag", action="append", default=[], dest="flags")
    parser.add_argument("--mount-top", action="append", default=[], dest="mount_tops")


def _parse_cli(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("toolchain-channel").add_argument("toolchain", type=Path)
    tag = sub.add_parser("image-tag")
    tag.add_argument("base_image_id")
    tag.add_argument("dockerfile", type=Path)
    tag.add_argument("toolchain", type=Path)
    _add_audit_args(sub.add_parser("verify"), require_receipt_dir=True)
    _add_audit_args(sub.add_parser("key"), require_receipt_dir=False)
    rec = sub.add_parser("record")
    _add_audit_args(rec, require_receipt_dir=True)
    rec.add_argument("--run-id", required=True)
    rec.add_argument("--expected-key")
    rec.add_argument("--trash-dir", type=Path)
    return parser.parse_args(argv)


def _dispatch_audit(args: argparse.Namespace, inputs: dict) -> int:
    if args.action == "key":
        print(compute_receipt_key(inputs))
        return 0
    label = "source-only" if args.scope == "source-only" else "Linux quality"
    if args.action == "verify":
        hit = verify_receipt(args.receipt_dir, args.scope, inputs)
        if hit is None:
            return 1
        print(f"Reusing passed {label} audit receipt {hit[0]} (key {hit[1]}, receipt SHA-256 {hit[2]}).")
        return 0
    recorded = record_receipt(args.receipt_dir, args.scope, inputs,
                              expected_key=args.expected_key, run_id=args.run_id, trash_dir=args.trash_dir)
    if recorded is None:
        print(f"Skipping {label} audit receipt write: inputs changed during audit.", file=sys.stderr)
        return 0
    print(f"Recorded passed {label} audit receipt {recorded[0]} (key {recorded[1]}, receipt SHA-256 {recorded[2]}).")
    return 0


def main(argv: list[str] | None = None) -> int:
    args = _parse_cli(sys.argv[1:] if argv is None else argv)
    if args.action == "toolchain-channel":
        print(parse_toolchain_channel(args.toolchain))
        return 0
    if args.action == "image-tag":
        print(compute_rust_image_tag(args.base_image_id, args.dockerfile, args.toolchain))
        return 0
    environ = dict(os.environ)
    cargo_home = args.cargo_home or Path(environ.get("CARGO_HOME") or (Path.home() / ".cargo"))
    inputs = build_inputs(
        scope=args.scope, root=args.root, flags=args.flags, environ=environ, cargo_home=cargo_home,
        mount_tops=args.mount_tops, audit_digest=args.audit_digest, receipt_dir=args.receipt_dir,
        rust_image=args.rust_image, rust_image_id=args.rust_image_id,
    )
    return _dispatch_audit(args, inputs)


if __name__ == "__main__":
    raise SystemExit(main())
