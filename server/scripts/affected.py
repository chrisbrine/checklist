"""Plan Cargo commands for the workspace paths changed since a Git base."""

import argparse
import json
import os
from pathlib import Path, PurePosixPath
import shlex
import subprocess


ROOT = Path(__file__).resolve().parent.parent
WORKSPACE_INPUTS = {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo/config.toml"}
DIFFTEST = "checklist-difftest"
DIFFTEST_INPUTS = ("crates/checklist-difftest/tests", "crates/checklist-difftest/fixtures")
PARITY_GATES = {"parity_communication", "parity_media", "parity_storage", "parity_workflow"}
CLI_NATIVE_PACKAGES = {"checklist-cli-native", "checklist-cli-host", "checklist-cli-capture"}
CLI_MOVE_PACKAGE = "checklist-cli-move"
IDENTITY_FIXTURE = "crates/checklist-difftest/tests/identity/fixtures.rs"
SWIFT_REFERENCE = "crates/checklist-difftest/tests/scenario_support/swift_reference.rs"
MEDIA_DECISION_PACKAGES = {"checklist-api", "checklist-domain", "checklist-store"}
ASSEMBLED_PACKAGES = CLI_NATIVE_PACKAGES | {
    "checklist-api", "checklist-cli", "checklist-client", "checklist-domain",
    "checklist-objects", "checklist-server", "checklist-store",
}
ASSEMBLED_INPUTS = (
    "crates/checklist-difftest/tests/assembly",
    "crates/checklist-difftest/tests/identity/fixtures.rs",
    "docs/server/api.md", "docs/server/architecture.md", "docs/server/auth.md", "docs/server/difftest.md",
    "Sources/ChecklistMCPServer", "scripts/mcp-smoke.py",
)
PARITY_EXTERNAL = (
    "docs/server/cache.md", "docs/server/objects.md", "docs/server/schema.md",
    "Sources/ChecklistCore", "Tests/ChecklistDifferentialReferenceTests",
    "apps/macos/Sources/ChecklistApp/Transport",
)
ASSEMBLED_EXTERNAL = tuple(
    path for path in ASSEMBLED_INPUTS if not path.startswith("crates/")
) + PARITY_EXTERNAL

# Keep gate ownership in sync with docs/server/work-breakdown.md. A new gate
# without ownership here runs when a Rust dependency of the harness changes.
GATE_PACKAGES = {
    "catalog": ASSEMBLED_PACKAGES,
    **dict.fromkeys(PARITY_GATES, ASSEMBLED_PACKAGES),
    "backup_records": {"checklist-api", "checklist-domain", "checklist-store"},
    "activity": {"checklist-api", "checklist-domain", "checklist-store"},
    "retention_records": {"checklist-api", "checklist-domain", "checklist-store"},
    "communication": {"checklist-api", "checklist-domain", "checklist-store"},
    "authority": {"checklist-api", "checklist-domain", "checklist-store"},
    "client_protocol": {"checklist-cli", "checklist-client"},
    "move_export": {"checklist-cli", "checklist-client", CLI_MOVE_PACKAGE},
    "move_import": {"checklist-store", "checklist-objects", "checklist-cli", CLI_MOVE_PACKAGE},
    "native_capture": ASSEMBLED_PACKAGES,
    "native_cli": ASSEMBLED_PACKAGES,
    "native_desktop": CLI_NATIVE_PACKAGES | {"checklist-cli", "checklist-store", "checklist-api"},
    "native_handoff": CLI_NATIVE_PACKAGES | {"checklist-cli", "checklist-store", "checklist-api"},
    "native_t3": ASSEMBLED_PACKAGES,
    "server_base": {"checklist-api", "checklist-client", "checklist-server"},
    "store_admission": {"checklist-store"},
    "identity": {"checklist-api", "checklist-store"},
    "media_authoring": {"checklist-api", "checklist-domain", "checklist-store"},
    **dict.fromkeys(("media_decisions", "media_decisions_terminal"), MEDIA_DECISION_PACKAGES),
    "media_intake": {"checklist-api", "checklist-domain", "checklist-objects", "checklist-store"},
    "owner_inbox": {"checklist-api", "checklist-domain", "checklist-store"},
    "owner_agents": {"checklist-api", "checklist-domain", "checklist-store"},
    "owner_slice": {"checklist-api", "checklist-store"},
    "project_transfer": {"checklist-api", "checklist-domain", "checklist-store"},
    "projects": {"checklist-api", "checklist-store"},
    "review": {"checklist-api", "checklist-domain", "checklist-store"},
    "s3_backend": {"checklist-transfer-edge"},
    "object_lifecycle": {"checklist-api", "checklist-objects", "checklist-store"},
    "object_retention": {"checklist-api", "checklist-objects", "checklist-store"},
    "triages": {"checklist-api", "checklist-store"},
}
GATE_PATHS = {
    "catalog": ASSEMBLED_INPUTS,
    **dict.fromkeys(
        PARITY_GATES, ASSEMBLED_INPUTS + PARITY_EXTERNAL + ("edge", "crates/checklist-difftest/tests/parity"),
    ),
    "backup_records": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "activity": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "retention_records": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "communication": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "authority": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "media_authoring": (IDENTITY_FIXTURE, SWIFT_REFERENCE),
    "media_decisions": (IDENTITY_FIXTURE,),
    "media_decisions_terminal": (
        IDENTITY_FIXTURE,
        "crates/checklist-difftest/tests/media_decisions/round_fixture.rs",
        "crates/checklist-difftest/tests/media_decisions/terminal.rs",
    ),
    "media_intake": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "owner_inbox": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "owner_agents": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "owner_slice": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "project_transfer": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "projects": (IDENTITY_FIXTURE, SWIFT_REFERENCE),
    "review": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "s3_backend": ("edge",),
    "move_export": ("crates/checklist-difftest/fixtures/7Aa",),
    "move_import": ("crates/checklist-difftest/fixtures/7Ab",),
    "native_capture": ASSEMBLED_INPUTS + (
        "crates/checklist-transfer-edge/src/transfer_edge/qualification/mod.rs",
    ),
    "native_cli": ASSEMBLED_INPUTS,
    "native_desktop": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "native_handoff": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "native_t3": (
        "crates/checklist-difftest/tests/identity/fixtures.rs",
        "crates/checklist-cli-native/src/providers/tests/t3",
    ),
    "object_lifecycle": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "object_retention": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "triages": (IDENTITY_FIXTURE, SWIFT_REFERENCE),
}
DATABASE_URL = "CHECKLIST_TEST_DATABASE_URL"
ASSEMBLED_SERVICE_GATES = {"catalog"} | PARITY_GATES
ASSEMBLED_ENV = (
    DATABASE_URL, "CHECKLIST_TEST_S3_ADDR", "CHECKLIST_3I_SERVER", "CHECKLIST_3I_SCRATCH",
    "CHECKLIST_3I_S3_ACCESS_FILE", "CHECKLIST_3I_S3_SECRET_FILE",
)
SERVICE_GATES = {
    "catalog": (*ASSEMBLED_ENV, "CHECKLIST_5B_SHIM"),
    **dict.fromkeys(PARITY_GATES, (*ASSEMBLED_ENV, "CHECKLIST_4B_PG_TOOLS")),
    "backup_records": (DATABASE_URL,),
    "activity": (DATABASE_URL,),
    "retention_records": (DATABASE_URL,),
    "communication": (DATABASE_URL,),
    "authority": (DATABASE_URL,),
    "client_protocol": (),
    "move_export": (),
    "move_import": (DATABASE_URL, "CHECKLIST_TEST_S3_ADDR"),
    "server_base": (),
    "native_capture": (DATABASE_URL, "CHECKLIST_TEST_S3_ADDR", "CHECKLIST_6D_SCRATCH"),
    "native_cli": (DATABASE_URL, "CHECKLIST_5B_SHIM", "CHECKLIST_6A_SCRATCH"),
    "native_desktop": (DATABASE_URL,),
    "native_handoff": (DATABASE_URL,),
    "native_t3": (DATABASE_URL,),
    "store_admission": (DATABASE_URL,),
    "identity": (DATABASE_URL,),
    "media_authoring": (DATABASE_URL,),
    "media_decisions": (DATABASE_URL,),
    "media_decisions_terminal": (DATABASE_URL,),
    "media_intake": (DATABASE_URL, "CHECKLIST_TEST_S3_ADDR"),
    "owner_inbox": (DATABASE_URL,),
    "owner_agents": (DATABASE_URL,),
    "owner_slice": (DATABASE_URL,),
    "project_transfer": (DATABASE_URL,),
    "projects": (DATABASE_URL,),
    "review": (DATABASE_URL,),
    "s3_backend": (DATABASE_URL, "CHECKLIST_TEST_S3_ADDR"),
    "object_lifecycle": (DATABASE_URL, "CHECKLIST_TEST_S3_ADDR"),
    "object_retention": (DATABASE_URL, "CHECKLIST_TEST_S3_ADDR"),
    "triages": (DATABASE_URL,),
}


def git_changed_paths(root, base):
    commit = subprocess.check_output(
        ["git", "rev-parse", "--verify", "--end-of-options", f"{base}^{{commit}}"], cwd=root
    ).strip().decode("ascii")
    inputs = [root.name, *ASSEMBLED_EXTERNAL]
    commands = (
        ["git", "diff", "--name-only", "--no-renames", "--relative", "-z", commit, "--", *inputs],
        ["git", "ls-files", "--others", "--exclude-standard", "-z", "--", *inputs],
    )
    return {
        os.fsdecode(path).removeprefix(f"{root.name}/")
        for command in commands
        for path in subprocess.check_output(command, cwd=root.parent).split(b"\0")
        if path
    }


def workspace_packages(root):
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"], cwd=root
    ))
    return [p for p in metadata["packages"] if p["id"] in metadata["workspace_members"]]


def within(path, prefix):
    return path == prefix or path.startswith(f"{prefix}/")


def reverse_dependents(changed, dependencies):
    affected = set(changed)
    while True:
        new = {name for name, deps in dependencies.items() if deps & affected} - affected
        if not new:
            return affected
        affected.update(new)


def owns_test_path(path, target, root, test_directory):
    source = PurePosixPath(Path(target["src_path"]).relative_to(root).as_posix())
    if path == source.as_posix():
        return True
    # Cargo accepts both tests/name.rs and tests/name/main.rs. Either may
    # keep its private helpers and fixtures under tests/name/.
    if within(source.as_posix(), test_directory):
        folder = PurePosixPath(test_directory) / target["name"]
        return within(path, folder.as_posix())
    return False


def affected_sets(root, paths, packages, build_only):
    roots = {Path(p["manifest_path"]).parent: p["name"] for p in packages}
    dependencies = {
        p["name"]: {roots[Path(d["path"])] for d in p["dependencies"]
                    if d.get("path") and Path(d["path"]) in roots}
        for p in packages
    }
    diff_root = next((p for p, name in roots.items() if name == DIFFTEST), None)
    diff_tests = (diff_root.relative_to(root) / "tests").as_posix() if diff_root else None
    targets = {
        t["name"]: t for p in packages if p["name"] == DIFFTEST
        for t in p["targets"] if "test" in t["kind"]
    }
    changed = set()
    gates = set()
    for path in paths:
        declared = {name for name, prefixes in GATE_PATHS.items() if name in targets
                    and any(within(path, prefix) for prefix in prefixes)}
        gates.update(declared)
        if diff_tests and (within(path, diff_tests) or any(
            path == Path(t["src_path"]).relative_to(root).as_posix() for t in targets.values()
        )):
            owned = {name for name, target in targets.items()
                     if owns_test_path(path, target, root, diff_tests)}
            # A helper outside a named target directory can be shared by all gates.
            gates.update(owned or declared or targets)
            continue

        if diff_root and within(path, (diff_root.relative_to(root) / "fixtures").as_posix()):
            gates.update(declared or targets)
            if declared:
                continue
        for parent in (root / path).parents:
            if parent in roots:
                changed.add(roots[parent])
                break
        if within(path, ".sqlx") and "checklist-store" in dependencies:
            changed.add("checklist-store")

    affected = reverse_dependents(changed, dependencies)
    if not build_only:
        for name in targets:
            if DIFFTEST in changed or GATE_PACKAGES.get(name, {DIFFTEST}) & affected:
                gates.add(name)
    return affected - {DIFFTEST}, DIFFTEST in changed, gates


def cargo_command(command, flags):
    args = ["cargo", command, "--locked", *flags]
    if command == "clippy":
        args.extend(["--", "-D", "warnings"])
    return args


def missing_service_input(gate):
    return next((name for name in SERVICE_GATES[gate] if not os.environ.get(name)), None)


def assembled_test_flags(gates):
    selected = gates & ASSEMBLED_SERVICE_GATES
    if selected and all(missing_service_input(gate) is None for gate in selected):
        return ["--features", "assembled-3i"]
    return []


def plan(root, paths, mode, all_requested=False):
    operations = ("clippy", "test") if mode == "check" else (mode,)
    move_binary = cargo_command("build", ["-p", "checklist-cli", "--bin", "checklist"])
    exemptions = sorted(paths & WORKSPACE_INPUTS)
    if all_requested or exemptions:
        reason = "--all requested" if all_requested else f"changed {', '.join(exemptions)}"
        commands = []
        for op in operations:
            if op == "test":
                commands.append(move_binary)
            flags = ["--workspace", "--all-targets"] if op == "clippy" else ["--workspace"]
            if op == "test":
                flags.extend(assembled_test_flags(set(SERVICE_GATES)))
            commands.append(cargo_command(op, flags))
        return f"Whole workspace ({reason}).", commands, set(SERVICE_GATES)

    source_paths = {
        path for path in paths
        if any(within(path, prefix) for prefix in (*DIFFTEST_INPUTS, *ASSEMBLED_EXTERNAL))
        or (not path.startswith("docs/")
            and PurePosixPath(path).suffix.lower() not in {".md", ".rst", ".adoc"})
    }
    if not source_paths:
        return "No affected Rust packages or differential gates.", [], set()
    packages, difftest_lib, gates = affected_sets(
        root, source_paths, workspace_packages(root), build_only=mode == "build"
    )
    if not packages and not difftest_lib and not gates:
        return "No affected Rust packages or differential gates.", [], set()
    if mode == "build" and difftest_lib and not gates:
        packages.add(DIFFTEST)
    package_flags = [arg for name in sorted(packages) for arg in ("-p", name)]
    gate_flags = [arg for name in sorted(gates) for arg in ("--test", name)]
    commands = []
    for op in operations:
        if op == "test" and {"move_export", "move_import"} & gates:
            commands.append(move_binary)
        if package_flags:
            flags = [*package_flags, "--all-targets"] if op == "clippy" else package_flags
            commands.append(cargo_command(op, flags))
        if op == "build" and gates:
            commands.append(cargo_command("test", ["-p", DIFFTEST, *gate_flags, "--no-run"]))
        elif op != "build" and (difftest_lib or gates):
            lib_flags = ["--lib"] if difftest_lib else []
            features = assembled_test_flags(gates) if op == "test" else []
            commands.append(cargo_command(op, ["-p", DIFFTEST, *lib_flags, *gate_flags, *features]))
    return "Affected Cargo commands:", commands, gates & SERVICE_GATES.keys()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", default="HEAD", help="Git commit to diff against (default HEAD)")
    parser.add_argument("--all", action="store_true", help="select the whole workspace")
    parser.add_argument("--mode", choices=("check", "build", "test"), default="check",
                        help="plan Clippy and tests (default), compile only, or test only")
    parser.add_argument("--run", action="store_true", help="execute the printed commands")
    parser.add_argument("--service-gates", action="store_true",
                        help="print only the selected service gate names")
    args = parser.parse_args()
    try:
        paths = set() if args.all else git_changed_paths(ROOT, args.base)
        reason, commands, gates = plan(ROOT, paths, args.mode, args.all)
        if args.service_gates:
            requested = os.environ.get("CHECKLIST_SERVICE_GATE")
            if requested:
                selected = set(requested.split(","))
                available = gates | ({"parity"} if gates & PARITY_GATES else set())
                unavailable = selected - available
                if unavailable:
                    parser.error(f"not affected service gates: {', '.join(sorted(unavailable))}")
                gates = selected
            for gate in sorted(gates):
                print(gate)
            return 0
        print(reason, flush=True)
        for command in commands:
            print(shlex.join(command), flush=True)
        delegated = set()
        if args.mode != "build":
            missing = {
                gate: missing_service_input(gate)
                for gate in sorted(gates)
            }
            assembled = gates & ASSEMBLED_SERVICE_GATES
            if any(missing[gate] for gate in assembled):
                delegated = assembled
                for gate in sorted(delegated):
                    detail = f" ({missing[gate]} unset)" if missing[gate] else ""
                    print(f"{gate} assembled cases delegated to service-gates.sh{detail}", flush=True)
            if not args.run:
                for gate, variable in missing.items():
                    if variable and gate not in delegated:
                        print(f"{gate} skipped: {variable} unset", flush=True)
            if any(missing.values()):
                replay = ["./scripts/service-gates.sh"]
                if args.all:
                    replay.append("--all")
                elif args.base != "HEAD":
                    replay.extend(["--base", args.base])
                print(f"Run service gates: {shlex.join(replay)}", flush=True)
        if args.run:
            for command in commands:
                subprocess.run(command, cwd=ROOT, check=True)
            if delegated:
                print("Local checks finished. Delegated assembled cases are still pending.", flush=True)
                return 2
    except subprocess.CalledProcessError as error:
        return error.returncode
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
