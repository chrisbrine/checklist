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


REFERENCE = "efa9a1e9a6ceef390f5db3f1a14638fdcaee7772"
MODES = ("build", "test", "check")
STORE = "checklist-store"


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


def selections(planner, root, paths, mode):
    _, commands, gates = planner.plan(root, paths, mode)
    selected = {("service", gate, planner.missing_service_input(gate) or "") for gate in gates}
    for command in commands:
        operation = command[1]
        options = (*(flag for flag in ("--all-targets", "--no-run") if flag in command),
                   *sorted(flags(command, "--features")))
        if "--workspace" in command:
            selected.add((operation, "workspace", *options))
        for package in flags(command, "-p"):
            tests = {("test", target) for target in flags(command, "--test")}
            binaries = {("bin", target) for target in flags(command, "--bin")}
            library = {("lib",)} if "--lib" in command else set()
            selected.update((operation, "package", package, *target, *options)
                            for target in tests | binaries | library or {("default",)})
    return selected


def prerequisite_configurations():
    catalog = dict.fromkeys(affected.SERVICE_GATES["catalog"], "fixture")
    parity = dict.fromkeys(affected.SERVICE_GATES["parity_storage"], "fixture")
    return ({}, catalog, parity, catalog | parity)


def map_successors(selections, current_packages):
    for item in selections:
        if len(item) < 4 or item[1] != "package" or item[2] in current_packages:
            yield item
        elif item[2] == STORE:
            successors = {name for name in current_packages if name.startswith(f"{STORE}-")}
            if not successors:
                raise AssertionError(f"No successor crates for {item[2]}")
            yield from ((item[0], item[1], name, *item[3:]) for name in successors)
        else:
            raise AssertionError(f"No successor crates for {item[2]}")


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
        cls.root = affected.ROOT
        repo = Path(os.environ.get("CHECKLIST_AFFECTED_REFERENCE_REPO", cls.root.parent))
        target = Path(os.environ.get("CARGO_TARGET_DIR", cls.root / "target")).resolve()
        cls.reference = reference_checkout(repo, target)
        cls.tracked = server_paths(git(repo, "ls-tree", "-r", "--name-only", "-z",
                                       REFERENCE, "--", "server"))
        cls.current = candidate_files(cls.root, repo)
        cls.inputs = sorted(cls.tracked | cls.current)
        cls.old_planner = load_reference(cls.reference)
        cls.new_packages = affected.workspace_packages(cls.root)

    def setUp(self):
        patcher = patch.object(affected, "workspace_packages", return_value=self.new_packages)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_all_tracked_server_inputs_preserve_reference_selections(self):
        started = monotonic()
        added = self.current - self.tracked
        removed = self.tracked - self.current
        origins = moved_origins(self.reference, self.root, removed, added, self.current)
        current_packages = crate_names(self.new_packages)

        failures = []
        environments = prerequisite_configurations()
        for env in environments:
            with patch.dict(os.environ, env, clear=True):
                failures.extend(self.missing_singletons(origins, current_packages, env))

        elapsed = monotonic() - started
        moved = sum(bool(old) for old in origins.values())
        print(f"Planner differential: {len(self.tracked)} reference paths ({len(removed)} deleted), "
              f"{len(added)} additions, "
              f"{moved} candidate paths with moved input coverage, "
              f"{len(self.inputs) * len(MODES) * len(environments)} comparisons in "
              f"{elapsed:.2f}s", flush=True)
        self.assertFalse(failures, f"{len(failures)} missing selections:\n" + "\n".join(failures[:30]))
        self.assertLess(elapsed, 120.0)

    def missing_singletons(self, origins, current_packages, env):
        @cache
        def before(path, mode):
            previous = selections(self.old_planner, self.reference, {path}, mode)
            return set(map_successors(previous, current_packages))

        for path in self.inputs:
            for mode in MODES:
                actual = selections(affected, self.root, {path}, mode)
                required = before(path, mode).union(*(before(old, mode) for old in origins[path]))
                missing = required - actual
                if missing:
                    yield f"{mode} {path} with {sorted(env)}: {sorted(missing)}"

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
                test_commands = [command for command in commands
                                 if command[1] == "test" and "--features" in command]
                self.assertEqual(len(test_commands), 1)
                self.assertEqual(flags(test_commands[0], "--test"), {"catalog", "native_handoff"})
                self.assertEqual(flags(test_commands[0], "--features"), {"assembled-3i"})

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
        environments = prerequisite_configurations()
        for env in environments:
            with patch.dict(os.environ, env, clear=True):
                self.assert_path_coverage(samples, env)
        print(f"Planner differential: {len(samples)} path sets, {len(environments)} "
              f"prerequisite configurations and {len(MODES)} modes in "
              f"{monotonic() - started:.2f}s", flush=True)

    def assert_path_coverage(self, samples, env):
        current_packages = crate_names(self.new_packages)

        @cache
        def singleton(path, mode):
            return selections(affected, self.root, {path}, mode)

        for paths in samples:
            for mode in MODES:
                actual = selections(affected, self.root, paths, mode)
                reference = selections(self.old_planner, self.reference, paths, mode)
                required = set(map_successors(reference, current_packages))
                singles = set().union(*(singleton(path, mode) for path in paths))
                missing = (required | singles) - actual
                self.assertFalse(missing, f"{mode} {sorted(paths)} with {sorted(env)}: {missing}")


if __name__ == "__main__":
    unittest.main()
