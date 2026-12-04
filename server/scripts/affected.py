"""Plan Cargo commands for the workspace paths changed since a Git base."""

import argparse
from functools import cached_property
import json
import os
from pathlib import Path, PurePosixPath
import shlex
import subprocess

from affected_inputs import TestInputs


ROOT = Path(__file__).resolve().parent.parent
WORKSPACE_INPUTS = {
    "Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml",
    ".cargo/config", ".cargo/config.toml",
}
DIFFTEST = "checklist-difftest"
DIFFTEST_FIXTURES = "crates/checklist-difftest/fixtures"
DIFFTEST_INPUTS = ("crates/checklist-difftest/tests", DIFFTEST_FIXTURES)
MOVE_FIXTURE_ROOTS = tuple(f"{DIFFTEST_FIXTURES}/{group}" for group in ("7Aa", "7Ab", "7Ac"))
STORE_CORE = "checklist-store-core"
STORE_RUNTIME = "checklist-store-runtime"
STORE_LEDGER = f"crates/{STORE_CORE}/migrations"
STORE_BASELINE_PREFIX = tuple(
    f"{STORE_LEDGER}/{migration}" for migration in (
        "020000_baseline.sql", "020001_baseline_reservations.sql", "020002_baseline_transfers.sql",
    )
)
IDENTITY_SQL = f"{STORE_LEDGER}/020100_identity.sql"
OBJECT_LIFECYCLE_SQL = f"{STORE_LEDGER}/040100_object_lifecycle.sql"
EDGE_QUALIFICATION_SQL = (*STORE_BASELINE_PREFIX, IDENTITY_SQL, OBJECT_LIFECYCLE_SQL,
                          f"{STORE_LEDGER}/030100_projects.sql",
                          f"{STORE_LEDGER}/040200_object_retention.sql")
PARITY_GATES = {
    "parity_communication", "parity_media", "parity_projects", "parity_storage",
    "parity_storage_access", "parity_streams", "parity_workflow",
}
PARITY_ROOT = "crates/checklist-difftest/tests/parity"
PARITY_SHARED_PATHS = {
    "parity_storage": ("crates/checklist-difftest/tests/object_retention/backup_identity.rs",),
}
CLI_MOVE_PACKAGE = "checklist-cli-move"
EDGE_PACKAGE = "checklist-transfer-edge"
TRANSFER_QUALIFICATION = f"crates/{EDGE_PACKAGE}/src/transfer_edge/qualification"
OBJECT_OPERATIONS = "checklist-object-operations"
OBJECT_RECOVERY = "checklist-object-recovery"
IDENTITY_FIXTURE = "crates/checklist-difftest/tests/identity/fixtures.rs"
SWIFT_REFERENCE = "crates/checklist-difftest/tests/scenario_support/swift_reference.rs"
IDENTITY_PACKAGES = {"checklist-domain", STORE_RUNTIME}
API_FIXTURE_PACKAGES = IDENTITY_PACKAGES | {"checklist-api"}
STORE_FACADE = "checklist-store"
NATIVE_PACKAGES = {"checklist-cli-native", "checklist-cli-host", "checklist-cli-capture"}
ASSEMBLED_PACKAGES = API_FIXTURE_PACKAGES | {
    "checklist-api-registry", "checklist-client", "checklist-server", STORE_FACADE,
}
# These routes also protect established consumers when the Cargo edge was split.
ROUTING_DEPENDENCIES = {
    "checklist-api": {STORE_FACADE},
    "checklist-api-registry": {STORE_FACADE},
    "checklist-server": {STORE_FACADE},
    STORE_FACADE: {"checklist-objects", STORE_RUNTIME},
}
REFERENCE_ASSEMBLY = NATIVE_PACKAGES | {
    "checklist-api", "checklist-cli", "checklist-client", "checklist-domain",
    "checklist-objects", "checklist-server", STORE_FACADE,
}
REFERENCE_STORE = {"checklist-api", "checklist-domain", STORE_FACADE}
REFERENCE_GATE_PACKAGES = {
    **dict.fromkeys((*PARITY_GATES, "catalog", "native_capture", "native_cli", "native_t3"),
                    REFERENCE_ASSEMBLY),
    **dict.fromkeys(("activity", "authority", "backup_records", "communication", "media_authoring",
                     "media_decisions", "media_decisions_terminal", "owner_agents", "owner_inbox",
                     "project_transfer", "retention_records"), REFERENCE_STORE),
    **dict.fromkeys(("identity", "owner_slice", "projects", "review", "triages"),
                    {"checklist-api", STORE_FACADE}),
    **dict.fromkeys(("native_desktop", "native_handoff"),
                    NATIVE_PACKAGES | {"checklist-api", "checklist-cli", STORE_FACADE}),
    **dict.fromkeys(("media_intake", "object_lifecycle", "object_retention"),
                    REFERENCE_STORE | {"checklist-objects"}),
    **dict.fromkeys(("move_import", "move_verify"),
                    {STORE_FACADE, "checklist-objects", "checklist-cli", CLI_MOVE_PACKAGE}),
    "store_admission": {STORE_FACADE},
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
    **dict.fromkeys(("catalog", "catalog_scoped", "scenarios"), ASSEMBLED_PACKAGES | {"checklist-cli"}),
    **dict.fromkeys(PARITY_GATES, ASSEMBLED_PACKAGES),
    **dict.fromkeys((
        "activity", "authority", "backup_records", "communication", "identity", "media_authoring",
        "media_decisions", "media_decisions_terminal", "native_handoff", "native_t3", "owner_agents",
        "owner_inbox", "owner_slice", "project_transfer", "projects", "retention_records", "review",
        "triages",
    ), API_FIXTURE_PACKAGES),
    "client_protocol": {"checklist-cli", "checklist-cli-host", "checklist-client", "checklist-domain"},
    "harness": API_FIXTURE_PACKAGES | {DIFFTEST},
    "move_export": {"checklist-cli", CLI_MOVE_PACKAGE},
    "move_import": IDENTITY_PACKAGES | {"checklist-cli", CLI_MOVE_PACKAGE},
    "move_verify": IDENTITY_PACKAGES | {"checklist-cli", CLI_MOVE_PACKAGE},
    "native_capture": IDENTITY_PACKAGES | {"checklist-cli", OBJECT_OPERATIONS, EDGE_PACKAGE},
    "native_cli": API_FIXTURE_PACKAGES | {
        "checklist-api-registry", "checklist-cli", "checklist-client", OBJECT_OPERATIONS, EDGE_PACKAGE,
    },
    "native_desktop": API_FIXTURE_PACKAGES | {
        "checklist-api-registry", "checklist-cli", "checklist-cli-native", "checklist-client",
    },
    "server_base": {"checklist-api", "checklist-client", "checklist-server"},
    "store_admission": {STORE_RUNTIME},
    "media_intake": API_FIXTURE_PACKAGES | {OBJECT_OPERATIONS, EDGE_PACKAGE},
    "s3_backend": {"checklist-objects", EDGE_PACKAGE},
    "object_lifecycle": API_FIXTURE_PACKAGES | {OBJECT_OPERATIONS, EDGE_PACKAGE},
    "object_retention": API_FIXTURE_PACKAGES | {"checklist-api-registry", OBJECT_OPERATIONS, OBJECT_RECOVERY},
}
GATE_PATHS = {
    "catalog": ASSEMBLED_INPUTS,
    "catalog_scoped": ASSEMBLED_INPUTS + ("crates/checklist-difftest/tests/catalog",),
    "scenarios": ASSEMBLED_INPUTS + ("crates/checklist-difftest/tests/scenario_support",),
    **{
        gate: ASSEMBLED_INPUTS + PARITY_EXTERNAL + ("edge", PARITY_ROOT)
        + PARITY_SHARED_PATHS.get(gate, ())
        for gate in PARITY_GATES
    },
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
    "harness": (IDENTITY_FIXTURE,),
    "s3_backend": ("edge", *EDGE_QUALIFICATION_SQL),
    "move_export": (MOVE_FIXTURE_ROOTS[0],),
    "move_import": (MOVE_FIXTURE_ROOTS[1],),
    "move_verify": (*MOVE_FIXTURE_ROOTS[1:], "crates/checklist-difftest/src/move_verify"),
    "native_capture": (*ASSEMBLED_INPUTS, TRANSFER_QUALIFICATION),
    "native_cli": ASSEMBLED_INPUTS,
    "native_desktop": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "native_handoff": ("crates/checklist-difftest/tests/identity/fixtures.rs",),
    "native_t3": (
        "crates/checklist-difftest/tests/identity/fixtures.rs",
        "crates/checklist-cli-native/src/providers/tests/t3",
    ),
    "object_lifecycle": (
        IDENTITY_FIXTURE, *STORE_BASELINE_PREFIX, IDENTITY_SQL, OBJECT_LIFECYCLE_SQL,
    ),
    "object_retention": (IDENTITY_FIXTURE, TRANSFER_QUALIFICATION),
    "triages": (IDENTITY_FIXTURE, SWIFT_REFERENCE),
}
FIXTURE_GATES = {
    "3A": ("projects", "parity_projects"),
    "3A/taxonomy-remap.json": ("parity_storage",),
    "3A0": ("owner_slice", "parity_projects"),
    "3B": ("triages", "parity_workflow"),
    "3C": ("authority", "parity_workflow"),
    "3D": ("review", "parity_workflow"),
    "3E": ("communication",),
    "3E/chart-numbers.json": ("communication", "parity_communication"),
    "3E/scenarios.json": ("parity_communication", "parity_workflow"),
    "3F": ("activity", "parity_communication"),
    "3Ga": ("media_authoring", "parity_media", "parity_storage"),
    "3Gb": ("media_intake",),
    "3Gb/intake.json": ("parity_media",),
    "3Gc": ("media_decisions",),
    "3Gc/scenarios.json": ("parity_media",),
    "3Ha": ("retention_records", "parity_storage"),
    "3Hb": ("backup_records",),
    "3Hc": ("project_transfer",),
    "3Hc/project.json": ("parity_storage",),
    "3Hc/scenarios.json": ("parity_storage",),
    "4A": ("object_lifecycle", "parity_storage"),
    "7Aa/make_capture.py": ("move_import",),
    "7Aa/schema.sql": ("move_import",),
}
for fixture_path, fixture_gates in FIXTURE_GATES.items():
    for gate in fixture_gates:
        GATE_PATHS[gate] = (*GATE_PATHS[gate], f"{DIFFTEST_FIXTURES}/{fixture_path}")

DATABASE_URL = "CHECKLIST_TEST_DATABASE_URL"
ASSEMBLED_SERVICE_GATES = {"catalog", "catalog_scoped", "scenarios"} | PARITY_GATES
NATIVE_FEATURE_TESTS = {"native_cli", "native_desktop", "native_handoff"}
ASSEMBLED_ENV = (
    DATABASE_URL, "CHECKLIST_TEST_S3_ADDR", "CHECKLIST_3I_SERVER", "CHECKLIST_3I_SCRATCH",
    "CHECKLIST_3I_S3_ACCESS_FILE", "CHECKLIST_3I_S3_SECRET_FILE",
    "CHECKLIST_3I_GARAGE_IMAGE_ID", "CHECKLIST_3I_GARAGE_CONFIG",
)
SERVICE_GATES = {
    "catalog": (*ASSEMBLED_ENV, "CHECKLIST_5B_SHIM"),
    "catalog_scoped": (*ASSEMBLED_ENV, "CHECKLIST_5B_SHIM"),
    "scenarios": (*ASSEMBLED_ENV, "CHECKLIST_5B_SHIM", "CHECKLIST_4B_PG_TOOLS", "CHECKLIST_6D_SCRATCH"),
    **dict.fromkeys(PARITY_GATES, (*ASSEMBLED_ENV, "CHECKLIST_4B_PG_TOOLS")),
    "parity_projects": ASSEMBLED_ENV,
    "backup_records": (DATABASE_URL,),
    "activity": (DATABASE_URL,),
    "retention_records": (DATABASE_URL,),
    "communication": (DATABASE_URL,),
    "authority": (DATABASE_URL,),
    "client_protocol": (),
    "move_export": (),
    "move_import": (DATABASE_URL, "CHECKLIST_TEST_S3_ADDR"),
    "move_verify": (DATABASE_URL, "CHECKLIST_TEST_S3_ADDR"),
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
    commands = (
        ["git", "diff", "--name-only", "--no-renames", "--relative", "-z", commit, "--"],
        ["git", "ls-files", "--others", "--exclude-standard", "-z", "--"],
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


class WorkspaceRoutes:
    def __init__(self, root, packages):
        self.root = root
        self.roots = {Path(p["manifest_path"]).parent: p["name"] for p in packages}
        # Cargo metadata supplies all target tables, including inactive
        # target-specific, dev and build dependencies. Keep their union.
        self.dependencies = {p["name"]: self.dependency_names(p["dependencies"]) for p in packages}
        self.target_difftest_dependencies = self.dependency_names(
            d for p in packages if p["name"] == DIFFTEST for d in p["dependencies"]
            if d.get("target")
        )
        self.diff_root = next((p.relative_to(root) for p, name in self.roots.items()
                               if name == DIFFTEST), None)
        self.targets = {
            t["name"]: t for p in packages if p["name"] == DIFFTEST
            for t in p["targets"] if "test" in t["kind"]
        }
        self.test_sources = {
            name: Path(target["src_path"]).relative_to(root).as_posix()
            for name, target in self.targets.items()
        }
        self.dependents = {}
        self.paths = {}

    def dependency_names(self, dependencies):
        return {self.roots[Path(dep["path"])] for dep in dependencies
                if dep.get("path") and Path(dep["path"]) in self.roots}

    @cached_property
    def test_inputs(self):
        package = PurePosixPath(self.root.name) / self.diff_root if self.diff_root else None
        return TestInputs(self.root, package, self.test_sources)

    def for_path(self, path, build_only):
        key = (path, build_only)
        if key not in self.paths:
            self.paths[key] = self.path_route(path, build_only)
        return self.paths[key]

    def path_route(self, path, build_only):
        gates = {name for name, prefixes in GATE_PATHS.items() if name in self.targets
                 and any(within(path, prefix) for prefix in prefixes)}
        gates.update(self.test_inputs.for_path(path))
        if self.diff_root is not None:
            tests = (self.diff_root / "tests").as_posix()
            if within(path, tests) or path in self.test_sources.values():
                owned = {name for name, target in self.targets.items()
                         if owns_test_path(path, target, self.root, tests)}
                # An unowned helper can be shared by every gate.
                return set(), False, gates | (owned or gates or self.targets.keys())
            if within(path, (self.diff_root / "fixtures").as_posix()):
                if gates and any(within(path, prefix) for prefix in MOVE_FIXTURE_ROOTS):
                    return set(), False, gates
                gates.update(self.targets)

        changed = self.changed_package(path)
        affected = self.package_dependents(changed)
        if affected & self.target_difftest_dependencies:
            gates.update(self.targets)
        if not build_only:
            for name in self.targets:
                owners = GATE_PACKAGES.get(name, {DIFFTEST}) | REFERENCE_GATE_PACKAGES.get(name, set())
                if changed == DIFFTEST or owners & affected:
                    gates.add(name)
        # Linux transfer qualification includes this raw SQL without a Cargo edge.
        if EDGE_PACKAGE in self.dependencies and path in EDGE_QUALIFICATION_SQL:
            affected.add(EDGE_PACKAGE)
        return (affected & self.dependencies.keys()) - {DIFFTEST}, changed == DIFFTEST, gates

    def package_dependents(self, changed):
        if changed not in self.dependents:
            self.dependents[changed] = routing_dependents(
                {changed} if changed else set(), self.dependencies,
            )
        return self.dependents[changed].copy()

    def changed_package(self, path):
        retired_store = STORE_FACADE not in self.dependencies and within(path, f"crates/{STORE_FACADE}")
        if STORE_CORE in self.dependencies and (retired_store or within(path, ".sqlx") or within(path, STORE_LEDGER)):
            return STORE_CORE
        return next((self.roots[parent] for parent in (self.root / path).parents
                     if parent in self.roots), None)

    def departed_manifest(self, path):
        manifest = PurePosixPath(path)
        return (manifest.name == "Cargo.toml" and manifest.parent.parent == PurePosixPath("crates")
                and self.changed_package(path) is None)


def routing_dependents(changed, dependencies):
    store_areas = {name for name in dependencies if name.startswith(f"{STORE_FACADE}-")}
    origins = changed | ({STORE_FACADE} if changed & store_areas else set())
    routing = {
        name: dependencies.get(name, set()) | ROUTING_DEPENDENCIES.get(name, set())
        for name in dependencies.keys() | ROUTING_DEPENDENCIES.keys()
    }
    affected = reverse_dependents(origins, routing)
    if STORE_FACADE in affected and STORE_FACADE not in dependencies:
        affected.update(store_areas)
    return affected


def cargo_command(command, flags):
    args = ["cargo", command, "--locked", *flags]
    if command == "clippy":
        args.extend(["--", "-D", "warnings"])
    return args


def missing_service_input(gate):
    return next((name for name in SERVICE_GATES[gate] if not os.environ.get(name)), None)


def source_input(path):
    return (any(within(path, prefix) for prefix in (*DIFFTEST_INPUTS, *ASSEMBLED_EXTERNAL))
            or (not path.startswith("docs/")
                and PurePosixPath(path).suffix.lower() not in {".md", ".rst", ".adoc"}))


def difftest_command(op, gates, library=False, extra=()):
    targets = [item for gate in sorted(gates) for item in ("--test", gate)]
    return cargo_command(op, ["-p", DIFFTEST, *(["--lib"] if library else []), *targets, *extra])


class Selection:
    def __init__(self, mode):
        self.mode = mode
        self.packages = set()
        self.gates = set()
        self.library = False
        self.workspace = False
        self.ready = ({gate for gate in ASSEMBLED_SERVICE_GATES if not missing_service_input(gate)}
                      if mode != "build" else set())

    def add(self, packages, difftest_lib, gates):
        self.packages.update(packages)
        self.gates.update(gates)
        if self.mode == "build" and difftest_lib:
            self.packages.add(DIFFTEST)
        self.library |= difftest_lib

    def test_commands(self, whole_assembled, assembled_flags):
        ready = self.gates & self.ready
        missing = (self.gates & ASSEMBLED_SERVICE_GATES) - self.ready
        # Adding a ready service gate cannot move an existing target out of
        # the default profile. Missing prerequisites keep the default run
        # of the whole selection, as in the reference planner.
        default = self.gates if missing else self.gates - ready
        if default or self.library:
            yield difftest_command("test", default, self.library)
        assembled = self.gates - missing if ready else set()
        if self.workspace and not whole_assembled:
            # A workspace feature run also enables native test cases outside
            # the assembled service group. Keep those whose inputs are ready.
            assembled |= self.ready
            if self.ready:
                assembled.update(gate for gate in NATIVE_FEATURE_TESTS
                                 if not missing_service_input(gate))
        if assembled:
            yield difftest_command("test", assembled, self.library and bool(ready),
                                   extra=assembled_flags)

    def commands(self):
        operations = ("clippy", "test") if self.mode == "check" else (self.mode,)
        package_flags = [arg for name in sorted(self.packages) for arg in ("-p", name)]
        assembled_flags = ("--features", "assembled-3i")
        for op in operations:
            if op == "test" and (self.workspace or "client_protocol" in self.gates):
                yield cargo_command("build", [
                    "-p", "checklist-cli", "-p", "checklist-cli-host",
                    "--bin", "checklist", "--example", "checklist-stdio-fixture",
                ])
            elif op == "test" and self.gates & {"move_export", "move_import", "move_verify"}:
                yield cargo_command("build", ["-p", "checklist-cli", "--bin", "checklist"])
            all_targets = ["--all-targets"] if op == "clippy" else []
            whole_assembled = op == "test" and self.ready == ASSEMBLED_SERVICE_GATES
            if self.workspace:
                features = assembled_flags if whole_assembled else ()
                yield cargo_command(op, ["--workspace", *all_targets, *features])
            if package_flags:
                yield cargo_command(op, [*package_flags, *all_targets])
            if op == "build" and self.gates:
                yield difftest_command("test", self.gates, extra=("--no-run",))
            if op == "clippy" and (self.library or self.gates):
                yield difftest_command(op, self.gates, self.library)
            if op == "test":
                yield from self.test_commands(whole_assembled, assembled_flags)


def plan(root, paths, mode, all_requested=False, *, routes=None):
    selected = Selection(mode)
    workspace_inputs = paths & WORKSPACE_INPUTS
    sources = {path for path in paths - WORKSPACE_INPUTS if source_input(path)}
    if sources and not all_requested:
        if routes is None:
            routes = WorkspaceRoutes(root, workspace_packages(root))
        workspace_inputs.update(path for path in sources if routes.departed_manifest(path))
        for path in sources:
            selected.add(*routes.for_path(path, build_only=mode == "build"))

    selected.workspace = all_requested or bool(workspace_inputs)
    commands = list(selected.commands())
    if mode == "check" and commands:
        # Source caps and limits for the whole workspace (about 25 s warm). The selected Cargo operations below run Clippy for
        # the selected crates; the full gate keeps the workspace-wide strict Clippy and the Linux audit.
        commands.insert(0, ["./scripts/check-quality.sh", "--source-only"])
    if selected.workspace:
        reason = "--all requested" if all_requested else f"changed {', '.join(sorted(workspace_inputs))}"
        return f"Whole workspace ({reason}).", commands, set(SERVICE_GATES)
    if not commands:
        return "No affected Rust packages or differential gates.", [], set()
    return "Affected Cargo commands:", commands, selected.gates & SERVICE_GATES.keys()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", default="HEAD", help="Git commit to diff against (default HEAD)")
    parser.add_argument("--all", action="store_true", help="select the whole workspace")
    parser.add_argument("--mode", choices=("check", "build", "test"), default="check",
                        help="plan the quality audit, Clippy and tests (default), compile only, or test only")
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
            delegated = {gate for gate in gates & ASSEMBLED_SERVICE_GATES if missing[gate]}
            for gate in sorted(delegated):
                print(f"{gate} assembled cases delegated to service-gates.sh ({missing[gate]} unset)",
                      flush=True)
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
