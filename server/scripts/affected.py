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

# Keep gate ownership in sync with docs/server/work-breakdown.md. A new gate
# without ownership here runs when a Rust dependency of the harness changes.
GATE_PACKAGES = {
    "backup_records": {"checklist-api", "checklist-domain", "checklist-store"},
    "activity": {"checklist-api", "checklist-domain", "checklist-store"},
    "retention_records": {"checklist-api", "checklist-domain", "checklist-store"},
    "communication": {"checklist-api", "checklist-domain", "checklist-store"},
    "authority": {"checklist-api", "checklist-domain", "checklist-store"},
    "client_protocol": {"checklist-cli", "checklist-client"},
    "server_base": {"checklist-api", "checklist-client", "checklist-server"},
    "store_admission": {"checklist-store"},
    "identity": {"checklist-api", "checklist-store"},
    "media_authoring": {"checklist-api", "checklist-domain", "checklist-store"},
    "media_decisions": {"checklist-api", "checklist-domain", "checklist-store"},
    "media_intake": {"checklist-api", "checklist-domain", "checklist-objects", "checklist-store"},
    "owner_slice": {"checklist-api", "checklist-store"},
    "project_transfer": {"checklist-api", "checklist-domain", "checklist-store"},
    "projects": {"checklist-api", "checklist-store"},
    "review": {"checklist-api", "checklist-domain", "checklist-store"},
    "s3_backend": {"checklist-objects"},
    "object_lifecycle": {"checklist-api", "checklist-objects", "checklist-store"},
    "object_retention": {"checklist-api", "checklist-objects", "checklist-store"},
    "triages": {"checklist-api", "checklist-store"},
}
GATE_PATHS = {
    "backup_records": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "activity": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "retention_records": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "communication": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "authority": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "media_authoring": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "media_decisions": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "media_intake": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "owner_slice": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "project_transfer": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "projects": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "review": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "s3_backend": ("edge",),
    "object_lifecycle": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "object_retention": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "triages": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
}
DATABASE_URL = "CHECKLIST_TEST_DATABASE_URL"
SERVICE_GATES = {
    "backup_records": (DATABASE_URL,),
    "activity": (DATABASE_URL,),
    "retention_records": (DATABASE_URL,),
    "communication": (DATABASE_URL,),
    "authority": (DATABASE_URL,),
    "client_protocol": (),
    "store_admission": (DATABASE_URL,),
    "identity": (DATABASE_URL,),
    "media_authoring": (DATABASE_URL,),
    "media_decisions": (DATABASE_URL,),
    "media_intake": (DATABASE_URL, "CHECKLIST_TEST_S3_ADDR"),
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
    commands = (
        ["git", "diff", "--name-only", "--no-renames", "--relative", "-z", commit, "--", "."],
        ["git", "ls-files", "--others", "--exclude-standard", "-z", "--", "."],
    )
    return {
        os.fsdecode(path)
        for command in commands
        for path in subprocess.check_output(command, cwd=root).split(b"\0")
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
        gates.update(name for name, prefixes in GATE_PATHS.items() if name in targets
                     and any(within(path, prefix) for prefix in prefixes))
        if diff_tests and (within(path, diff_tests) or any(
            path == Path(t["src_path"]).relative_to(root).as_posix() for t in targets.values()
        )):
            owned = {name for name, target in targets.items()
                     if owns_test_path(path, target, root, diff_tests)}
            # A helper outside a named target directory can be shared by all gates.
            gates.update(owned or targets)
            continue

        for parent in (root / path).parents:
            if parent in roots:
                changed.add(roots[parent])
                break
        if within(path, ".sqlx") and "checklist-store" in dependencies:
            changed.add("checklist-store")
        if diff_root and within(path, (diff_root.relative_to(root) / "fixtures").as_posix()):
            gates.update(targets)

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


def plan(root, paths, mode, all_requested=False):
    operations = ("clippy", "test") if mode == "check" else (mode,)
    exemptions = sorted(paths & WORKSPACE_INPUTS)
    if all_requested or exemptions:
        reason = "--all requested" if all_requested else f"changed {', '.join(exemptions)}"
        commands = [cargo_command(op, ["--workspace", "--all-targets"]
                                  if op == "clippy" else ["--workspace"]) for op in operations]
        return f"Whole workspace ({reason}).", commands, set(SERVICE_GATES)

    source_paths = {
        path for path in paths
        if any(within(path, prefix) for prefix in DIFFTEST_INPUTS)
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
        if package_flags:
            flags = [*package_flags, "--all-targets"] if op == "clippy" else package_flags
            commands.append(cargo_command(op, flags))
        if op == "build" and gates:
            commands.append(cargo_command("test", ["-p", DIFFTEST, *gate_flags, "--no-run"]))
        elif op != "build" and (difftest_lib or gates):
            lib_flags = ["--lib"] if difftest_lib else []
            commands.append(cargo_command(op, ["-p", DIFFTEST, *lib_flags, *gate_flags]))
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
                if requested not in gates:
                    parser.error(f"{requested} is not an affected service gate")
                gates = {requested}
            for gate in sorted(gates):
                print(gate)
            return 0
        print(reason, flush=True)
        for command in commands:
            print(shlex.join(command), flush=True)
        if args.mode != "build":
            missing = {
                gate: next((name for name in SERVICE_GATES[gate] if name not in os.environ), None)
                for gate in sorted(gates)
            }
            if not args.run:
                for gate, variable in missing.items():
                    if variable:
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
    except subprocess.CalledProcessError as error:
        return error.returncode
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
