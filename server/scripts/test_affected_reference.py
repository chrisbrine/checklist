"""Compare the real affected planners against the pinned Phase B reference."""

from collections import defaultdict
from functools import cache
from io import BytesIO
import hashlib
import importlib.util
import os
from pathlib import Path
from random import Random
import subprocess
import tarfile
from time import monotonic
import tomllib
import unittest
from unittest.mock import patch

import affected
from affected_reference_retired import active_selections, is_retired_path
from affected_store import STORE_CORE, STORE_FOUNDATION, is_store_area
from test_affected_store import independent_required_gates


REFERENCE = "efa9a1e9a6ceef390f5db3f1a14638fdcaee7772"
MODES = ("build", "test", "check")
STORE = "checklist-store"
DECOUPLED = {"checklist-objects", "checklist-transfer-edge", "checklist-object-operations", "checklist-object-recovery", "checklist-api-identity", "checklist-api-objects", "checklist-api-backup"}
DECOUPLED_GATES = {"checklist-objects", "checklist-transfer-edge", "checklist-api-identity", "checklist-api-objects", "checklist-api-backup"}
EDGE_FIXTURES = "crates/checklist-transfer-edge/src/transfer_edge/qualification/"
# object_lifecycle reads the same fixture file as the others. Until CL-822 a Cargo run of its own hid that.
EDGE_FIXTURE_TESTS = {"s3_backend", "native_capture", "object_retention", "object_lifecycle", "backup_capture", "incremental_backups", "upload_reconcile"}


def git(repo, *args):
    return subprocess.check_output(("git", "-C", repo, *args))


def server_paths(output):
    return {os.fsdecode(path).removeprefix("server/") for path in output.split(b"\0") if path}


def reference_checkout(repo, target):
    snapshot = target / "affected-reference" / REFERENCE
    snapshot.mkdir(parents=True, exist_ok=True)
    archive = git(repo, "archive", "--format=tar", REFERENCE, "server")
    with tarfile.open(fileobj=BytesIO(archive)) as contents:
        contents.extractall(snapshot, filter="data")
    return snapshot / "server"


def candidate_files(root, repo):
    if root.parent.resolve() == repo.resolve():
        paths = server_paths(git(repo, "ls-files", "-z", "--cached", "--others",
                                 "--exclude-standard", "--", "server"))
        return {path for path in paths if (root / path).is_file()}
    # Exported lanes have no index. All server inputs are present on disk.
    paths = set()
    for directory, children, files in os.walk(root):
        children[:] = [name for name in children if name not in {"target", ".git", "__pycache__"}]
        paths.update((Path(directory) / name).relative_to(root).as_posix()
                     for name in files if not name.startswith(".DS_Store"))
    return paths


def load_reference(root):
    spec = importlib.util.spec_from_file_location("affected_reference", root / "scripts/affected.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    # The pinned planner resolves paths independently of service prerequisites.
    # Reuse that work while running its command planning for each environment.
    affected_sets = module.affected_sets

    @cache
    def routes(paths, build_only):
        packages, library, gates = affected_sets(root, paths, metadata, build_only)
        return frozenset(packages), library, gates

    metadata = module.workspace_packages(root)

    def cached_affected_sets(_root, paths, _packages, build_only):
        packages, library, gates = routes(frozenset(paths), build_only)
        return set(packages), library, gates

    module.workspace_packages = lambda _root: metadata
    module.affected_sets = cached_affected_sets
    return module


def crate_names(packages):
    return {package["name"] for package in packages}


def flags(command, flag):
    return {value for option, value in zip(command, command[1:]) if option == flag}


def normalized_features(command):
    raw = {item for value in flags(command, "--features") for item in value.split(",") if item}
    return {item.removeprefix(f"{affected.DIFFTEST}/") for item in raw if item != affected.DEV_FEATURES_FLAG}

def selections(planner, root, paths, mode, **options):
    _, commands, gates = planner.plan(root, paths, mode, **options)
    selected = {("service", gate, planner.missing_service_input(gate) or "") for gate in gates}
    for command in commands:
        if command[0] != "cargo":
            continue
        operation = command[1]
        opts = (*(f for f in ("--all-targets", "--no-run") if f in command), *sorted(normalized_features(command)))
        if "--workspace" in command:
            selected.add((operation, "workspace", *opts))
        for package in flags(command, "-p") - {affected.DEV_FEATURES_PKG}:
            targets = ({("test", t) for t in flags(command, "--test")}
                       | {("bin", t) for t in flags(command, "--bin")}
                       | ({("lib",)} if "--lib" in command else set()) or {("default",)})
            selected.update((operation, "package", package, *t, *opts) for t in targets)
    return selected


def prerequisite_configurations():
    catalog = dict.fromkeys(affected.SERVICE_GATES["catalog"], "fixture")
    parity = dict.fromkeys(affected.SERVICE_GATES["parity_storage"], "fixture")
    return ({}, catalog, parity, catalog | parity)


def test_targets(packages):
    return {t["name"]: t for p in packages if p["name"] == affected.DIFFTEST
            for t in p["targets"] if "test" in t["kind"]}


def selected_tests(targets, mode):
    for name in targets:
        if mode == "build":
            yield ("test", "package", affected.DIFFTEST, "test", name, "--no-run")
        else:
            if mode == "check":
                yield ("clippy", "package", affected.DIFFTEST, "test", name)
            profile = ("assembled-3i",) if name in affected.ASSEMBLED_SERVICE_GATES and (
                not affected.missing_service_input(name)
            ) else ()
            yield ("test", "package", affected.DIFFTEST, "test", name, *profile)


def missing_selections(required, actual, reference):
    workspace_feature = ("test", "workspace", "assembled-3i")
    if workspace_feature in required and workspace_feature not in actual:
        # New gates can require more setup. Default workspace tests plus
        # runnable historical feature consumers cover the same old cases.
        old_features = {"catalog", "parity_communication", "parity_media", "parity_storage",
                        "parity_workflow", "native_cli", "native_desktop", "native_handoff"}
        named = {("test", "package", affected.DIFFTEST, "test", gate, "assembled-3i")
                 for gate in old_features if not reference.missing_service_input(gate)}
        required = (required - {workspace_feature}) | named | {("test", "workspace")}
    return required - actual


def map_successors(selections, current_packages, core_dependents):
    store_successors = {name for name in core_dependents if name.startswith(f"{STORE}-")}
    for item in active_selections(selections, affected.DIFFTEST):
        if len(item) < 4 or item[1] != "package" or item[2] in current_packages:
            yield item
        elif item[2] == STORE:
            if not store_successors:
                raise AssertionError(f"No successor crates for {item[2]}")
            yield from ((item[0], item[1], name, *item[3:]) for name in store_successors)
        else:
            raise AssertionError(f"No successor crates for {item[2]}")


def dependent_packages(packages, owner):
    consumers = defaultdict(set)
    for package in packages:
        for dependency in package["dependencies"]:
            if dependency.get("path"):
                consumers[dependency["name"]].add(package["name"])
    pending = [owner]
    seen = set()
    while pending:
        name = pending.pop()
        if name not in seen:
            seen.add(name)
            pending.extend(consumers[name])
    return seen - {affected.DIFFTEST, affected.DEV_FEATURES_PKG}


def explicit_package_scopes(packages, files, excluded):
    crates = {p["name"] for p in packages if p["name"].startswith(f"{STORE}-") or p["name"] in DECOUPLED}
    expected = {crate: dependent_packages(packages, crate) for crate in crates}
    return {
        path: (crate, expected[crate])
        for path in files - excluded
        if affected.source_input(path) and path.startswith("crates/")
        and (crate := path.split("/", 2)[1]) in expected
    }


def package_operations(mode):
    return ("clippy", "test") if mode == "check" else (mode,)


def package_case(entry, mode):
    operation, kind, *fields = entry
    return operation in package_operations(mode) and kind == "package" and fields[1] == "default"


def gate_case(entry):
    return entry[0] == "service" or (
        len(entry) >= 5 and entry[1:4] == ("package", affected.DIFFTEST, "test")
    )


def expected_packages(packages, mode):
    return {(op, "package", name, "default", *(("--all-targets",) if op == "clippy" else ()))
            for op in package_operations(mode) for name in packages}


def narrowed_gate_crates(packages):
    return {p["name"] for p in packages if p["name"] in DECOUPLED_GATES or (
        is_store_area(p["name"]) and p["name"] not in STORE_FOUNDATION
    )}


def expected_gates(routes, crate, path, mode, required_gates):
    """Build non-tautological gate expectations from Rust sources, not affected.GATE_PACKAGES."""
    gates = routes.gates_for_path(path) | (required_gates.get(crate, set()) & routes.targets.keys() if mode != "build" else set())
    required = set(selected_tests(gates, mode)) | {
        ("service", g, affected.missing_service_input(g) or "") for g in gates & affected.SERVICE_GATES.keys()
    }
    return required


def source_package_requirements(prior, explicit, mode, *, replace_gates=False):
    cli_bin = ("build", "package", "checklist-cli", "bin", "checklist")
    return explicit | {
        e for e in prior
        if not package_case(e, mode) and not (replace_gates and (gate_case(e) or e == cli_bin))
    }


def edge_fixture_requirements(mode):
    required = ({("test", "package", "checklist-transfer-edge", "lib", "--no-run")} if mode == "build"
                else expected_packages({"checklist-transfer-edge"}, mode))
    required.update(selected_tests(EDGE_FIXTURE_TESTS, mode))
    required.update(("service", gate, affected.missing_service_input(gate) or "")
                    for gate in EDGE_FIXTURE_TESTS)
    return required


def fingerprint(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").digest()


def declared_moves(root):
    for mapping in (root.parent / "quality" / "moves").glob("*.toml"):
        for entry in tomllib.loads(mapping.read_text()).get("move", ()):
            old, new = (entry[key].split("::", 1)[0] for key in ("from", "to"))
            if old.startswith("server/") and new.startswith("server/"):
                yield old.removeprefix("server/"), new.removeprefix("server/")


def moved_origins(reference, candidate, removed, added, current):
    origins = defaultdict(set)
    # The store split moved and rewrote modules across many area crates. Every
    # added area input must retain the union of the departed façade's routes.
    store_inputs = {path for path in removed if path.startswith(f"crates/{STORE}/")}
    by_digest = defaultdict(set)
    for path in removed:
        by_digest[fingerprint(reference / path)].add(path)
    for path in added:
        origins[path].update(by_digest[fingerprint(candidate / path)])
        if path.startswith(f"crates/{STORE}-"):
            origins[path].update(store_inputs)
    for old, new in declared_moves(candidate):
        if old in removed and new in current:
            origins[new].add(old)
    return origins


class ReferencePlannerTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.root = Path(os.environ.get("CHECKLIST_AFFECTED_CANDIDATE_ROOT", affected.ROOT)).resolve()
        repo = Path(os.environ.get("CHECKLIST_AFFECTED_REFERENCE_REPO", affected.ROOT.parent))
        target = Path(os.environ.get("CARGO_TARGET_DIR", cls.root / "target")).resolve()
        cls.reference = reference_checkout(repo, target)
        cls.tracked = server_paths(git(repo, "ls-tree", "-r", "--name-only", "-z",
                                       REFERENCE, "--", "server"))
        cls.current = candidate_files(cls.root, repo)
        cls.retired_paths = {p for p in cls.tracked - cls.current if is_retired_path(p)}
        cls.edge_fixtures = {path for path in cls.current if path.startswith(EDGE_FIXTURES)
                             and path.endswith(".rs") and path != EDGE_FIXTURES + "mod.rs"}
        cls.inputs = sorted((cls.tracked - cls.retired_paths) | cls.current)
        cls.old_planner = load_reference(cls.reference)
        cls.new_packages = affected.workspace_packages(cls.root)
        cls.core_dependents = dependent_packages(cls.new_packages, STORE_CORE)
        excluded_scopes = cls.edge_fixtures | set(affected.EDGE_QUALIFICATION_SQL)
        cls.package_scopes = explicit_package_scopes(cls.new_packages, cls.current, excluded_scopes)
        cls.routes = affected.WorkspaceRoutes(cls.root, cls.new_packages)
        cls.narrowed_crates = narrowed_gate_crates(cls.new_packages)
        cls.required_gates = independent_required_gates(cls.root, cls.routes)
        cls.old_targets = test_targets(cls.old_planner.workspace_packages(cls.reference))
        cls.current_targets = test_targets(cls.new_packages)
        # The reference's unknown-test fallback covers its own tree. New
        # named inputs have current owners, and moves are checked separately.
        cls.new_test_inputs = {
            path: cls.owners(affected, cls.root, cls.current_targets, path)
            for path in cls.current - cls.tracked
            if any(affected.within(path, prefix) for prefix in affected.DIFFTEST_INPUTS)
            and not cls.owners(cls.old_planner, cls.reference, cls.old_targets, path)
        }

    def setUp(self):
        patcher = patch.object(affected, "workspace_packages", return_value=self.new_packages)
        patcher.start()
        self.addCleanup(patcher.stop)

    def select_current(self, paths, mode):
        return selections(affected, self.root, paths, mode, routes=self.routes)

    def reference_inputs(self, paths):
        return paths - self.new_test_inputs.keys() - self.edge_fixtures

    def test_shared_edge_qualification_build_includes_the_unit_library(self):
        path = EDGE_FIXTURES + "mod.rs"
        selected = self.select_current({path}, "build")
        self.assertIn(("test", "package", "checklist-transfer-edge", "lib", "--no-run"), selected)

    @staticmethod
    def owners(planner, root, targets, path):
        tests = affected.DIFFTEST_INPUTS[0]
        return {name for name, target in targets.items()
                if planner.owns_test_path(path, target, root, tests)
                or any(affected.within(path, prefix)
                       for prefix in planner.GATE_PATHS.get(name, ()))}

    def test_all_tracked_server_inputs_preserve_reference_selections(self):
        started = monotonic()
        added = self.current - self.tracked
        removed = self.tracked - self.current
        origins = moved_origins(self.reference, self.root, removed, added, self.current)
        current_packages = crate_names(self.new_packages)

        failures = 0
        examples = []
        environments = prerequisite_configurations()
        for env in environments:
            with patch.dict(os.environ, env, clear=True):
                for missing in self.missing_singletons(origins, current_packages, env):
                    failures += 1
                    if len(examples) < 30:
                        examples.append(missing)

        elapsed = monotonic() - started
        moved = sum(bool(old) for old in origins.values())
        print(f"Planner differential: {len(self.tracked)} reference paths ({len(removed)} deleted), "
              f"{len(added)} additions, "
              f"{moved} candidate paths with moved input coverage, "
              f"{len(self.inputs) * len(MODES) * len(environments)} comparisons in "
              f"{elapsed:.2f}s", flush=True)
        self.assertEqual(failures, 0, f"{failures} missing selections:\n" + "\n".join(examples))
        self.assertLess(elapsed, 90.0)

    def missing_singletons(self, origins, current_packages, env):
        @cache
        def before(path, mode):
            previous = selections(self.old_planner, self.reference, self.reference_inputs({path}), mode)
            return set(map_successors(previous, current_packages, self.core_dependents))

        # Thousands of store files have the same origins, so their selections are joined once.
        inherited = cache(lambda olds, mode: set().union(*(before(old, mode) for old in olds)))

        for path in self.inputs:
            for mode in MODES:
                actual = self.select_current({path}, mode)
                if path in self.edge_fixtures:
                    missing = edge_fixture_requirements(mode) ^ actual
                    if missing:
                        yield f"{mode} {path} with {sorted(env)}: {sorted(missing)}"
                    continue
                required = before(path, mode) | inherited(frozenset(origins[path]), mode)
                if scope := self.package_scopes.get(path):
                    crate, packages = scope
                    narrowed = crate in self.narrowed_crates
                    explicit = expected_packages(packages, mode)
                    if narrowed:
                        explicit |= expected_gates(self.routes, crate, path, mode, self.required_gates)
                    required = source_package_requirements(required, explicit, mode, replace_gates=narrowed)
                if path in self.new_test_inputs:
                    owners = self.new_test_inputs[path]
                    if not owners:
                        self.assertTrue(actual, f"{mode} {path} has no fallback selection")
                    required.update(selected_tests(owners, mode))
                missing = missing_selections(required, actual, self.old_planner)
                if missing:
                    yield f"{mode} {path} with {sorted(env)}: {sorted(missing)}"

    def test_current_leaf_packages_use_the_exact_cargo_closure(self):
        for path, (_, packages) in self.package_scopes.items():
            for mode in MODES:
                actual = self.select_current({path}, mode)
                self.assertEqual({item for item in actual if package_case(item, mode)},
                                 expected_packages(packages, mode), path)

    def test_partial_prerequisites_preserve_the_reference_catalog_cases(self):
        diff = "crates/checklist-difftest/tests"
        paths = {f"{diff}/catalog.rs", f"{diff}/object_retention/backup_identity.rs"}
        prerequisites = dict.fromkeys(affected.SERVICE_GATES["catalog"], "fixture")
        with patch.dict(os.environ, prerequisites, clear=True):
            for mode in ("test", "check"):
                expected = ("test", "package", affected.DIFFTEST, "test", "catalog", "assembled-3i")
                self.assertIn(expected, selections(self.old_planner, self.reference, paths, mode))
                actual = selections(affected, self.root, paths, mode)
                self.assertIn(expected, actual)
                self.assertIn(("service", "parity_storage", "CHECKLIST_4B_PG_TOOLS"), actual)
                self.assertNotIn(
                    ("test", "package", affected.DIFFTEST, "test", "parity_storage", "assembled-3i"),
                    actual,
                )

    def test_catalog_and_native_handoff_share_the_assembled_feature(self):
        diff = "crates/checklist-difftest/tests"
        paths = {f"{diff}/catalog.rs", f"{diff}/native_handoff.rs"}
        prerequisites = dict.fromkeys(affected.SERVICE_GATES["catalog"], "fixture")
        with patch.dict(os.environ, prerequisites, clear=True):
            for mode in ("test", "check"):
                expected = {("test", "package", affected.DIFFTEST, "test", gate, "assembled-3i")
                            for gate in ("catalog", "native_handoff")}
                self.assertLessEqual(
                    expected, selections(self.old_planner, self.reference, paths, mode))
                _, commands, _ = affected.plan(self.root, paths, mode)
                test_commands = [c for c in commands if c[1] == "test" and normalized_features(c)]
                self.assertEqual(len(test_commands), 1)
                self.assertEqual(flags(test_commands[0], "--test"), {"catalog", "native_handoff"})
                self.assertEqual(normalized_features(test_commands[0]), {"assembled-3i"})

    def test_parity_only_keeps_default_object_retention_test(self):
        paths = {"crates/checklist-difftest/tests/object_retention/backup_identity.rs"}
        prerequisites = dict.fromkeys(affected.SERVICE_GATES["parity_storage"], "fixture")
        with patch.dict(os.environ, prerequisites, clear=True):
            for mode in ("test", "check"):
                expected = ("test", "package", affected.DIFFTEST, "test", "object_retention")
                self.assertIn(expected, selections(self.old_planner, self.reference, paths, mode))
                actual = selections(affected, self.root, paths, mode)
                self.assertIn(expected, actual)
                self.assertIn((*expected[:-1], "parity_storage", "assembled-3i"), actual)

    def test_path_sets_preserve_reference_targets_and_features(self):
        started = monotonic()
        random = Random(0xEFA9A1E)
        samples = [set(random.sample(self.inputs, random.randint(2, 6))) for _ in range(320)]
        fixture = EDGE_FIXTURES + "cases/exact.rs"
        samples.append({fixture, "crates/checklist-transfer-edge/src/transfer_edge/mod.rs"})
        samples.append({fixture, "crates/checklist-difftest/tests/identity/fixtures.rs"})
        environments = prerequisite_configurations()
        for env in environments:
            with patch.dict(os.environ, env, clear=True):
                self.assert_path_coverage(samples, env)
        elapsed = monotonic() - started
        print(f"Planner differential: {len(samples)} path sets, {len(environments)} "
              f"prerequisite configurations and {len(MODES)} modes in "
              f"{elapsed:.2f}s", flush=True)
        self.assertLess(elapsed, 90.0)

    def tight_path_requirements(self, required, paths, tight, mode, current_packages):
        packages = set().union(*(self.package_scopes[path][1] for path in tight))
        explicit = expected_packages(packages, mode)
        narrowed = {p for p in tight if self.package_scopes[p][0] in self.narrowed_crates}
        if narrowed:
            for path in narrowed:
                explicit.update(expected_gates(self.routes, self.package_scopes[path][0], path, mode, self.required_gates))
            legacy = selections(self.old_planner, self.reference, self.reference_inputs(paths - self.package_scopes.keys()), mode)
            explicit.update(map_successors(legacy, current_packages, self.core_dependents))
            if preserved := tight - narrowed:
                pres = selections(self.old_planner, self.reference, self.reference_inputs(preserved), mode)
                explicit.update(e for e in map_successors(pres, current_packages, self.core_dependents) if not package_case(e, mode))
        return source_package_requirements(required, explicit, mode, replace_gates=bool(narrowed))

    def assert_path_coverage(self, samples, env):
        current_packages = crate_names(self.new_packages)

        @cache
        def singleton(path, mode):
            return self.select_current({path}, mode)

        for paths in samples:
            for mode in MODES:
                actual = self.select_current(paths, mode)
                reference = selections(self.old_planner, self.reference, self.reference_inputs(paths), mode)
                required = set(map_successors(reference, current_packages, self.core_dependents))
                if tight := paths & self.package_scopes.keys():
                    required = self.tight_path_requirements(required, paths, tight, mode, current_packages)
                singles = set().union(*(singleton(path, mode) for path in paths))
                missing = missing_selections(required, actual, self.old_planner) | (singles - actual)
                self.assertFalse(missing, f"{mode} {sorted(paths)} with {sorted(env)}: {missing}")


if __name__ == "__main__":
    unittest.main()
