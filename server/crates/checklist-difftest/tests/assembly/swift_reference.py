"""Produce candidate-bound 3I observations in the fixed Swift build lane."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import time


ROOT = Path(__file__).resolve().parents[5]
SERVER = ROOT / "server"
FIXTURES = SERVER / "crates/checklist-difftest/fixtures"
LANE = ROOT / ".local/swift-ws/wSRV"
TARGET = "ChecklistDifferentialReferenceTests"
INPUTS = {
    "2D": ("OwnerSettingsTests/testScriptedSettings", "CHECKLIST_DIFFERENTIAL_RUN", {
        "case.json": FIXTURES.parent / "tests/harness/owner-switch.json",
    }, "result.json"),
    "3B": ("TriageCases/test3B", "CHECKLIST_3B_RUN", {"scenarios.json": "3B/scenarios.json"}, "observed.json"),
    "3C": ("AuthorityCases/test3C", "CHECKLIST_3C_RUN", {"scenarios.json": "3C/scenarios.json"}, "observed.json"),
    "3D": ("ReviewCases/test3D", "CHECKLIST_3D_RUN", {"scenarios.json": "3D/scenarios.json"}, "observed.json"),
    "3E": ("CommunicationCases/test3E", "CHECKLIST_3E_RUN", {
        "scenarios.json": "3E/scenarios.json", "chart-numbers.json": "3E/chart-numbers.json",
    }, "observed.json"),
    "3E-mentions": ("CommunicationCases/testPreparedMentions", "CHECKLIST_3I_MENTIONS_RUN", {}, "observed.json"),
    "3F": ("ActivityCases/test3F", "CHECKLIST_3F_RUN", {"scenarios.json": "3F/scenarios.json"}, "observed.json"),
    "3Ga": ("MediaAuthoringCases/test3Ga", "CHECKLIST_3GA_RUN", {"3Ga.json": "3Ga/scoped-authoring.json"}, "3Ga-result.json"),
    "3Gb-frozen": ("MediaIntakeCases/testFrozenIntakeAndPublication", "CHECKLIST_3GB_RUN",
                   {"intake.json": "3Gb/intake.json"}, "3Gb-frozen.json"),
    "3Gb-fence": ("MediaIntakeCases/testSelectedFileRemovalFence", "CHECKLIST_3GB_RUN",
                  {"intake.json": "3Gb/intake.json"}, "3Gb-fence.json"),
    "3Gc": ("MediaDecisionCases/test3Gc", "CHECKLIST_3GC_RUN", {"scenarios.json": "3Gc/scenarios.json"}, "3Gc-swift.json"),
    "3Gc-terminal": ("MediaDecisionCases/testTerminalWarningRouting", "CHECKLIST_3GC_RUN",
                     {"scenarios.json": "3Gc/scenarios.json"}, "3Gc-terminal.json"),
    "3Gc-linked-results": ("MediaDecisionCases/testLinkedResults", "CHECKLIST_3GC_RUN",
                           {"scenarios.json": "3Gc/scenarios.json"}, "3Gc-linked-results.json"),
    "3Ha": ("RetentionCases/test3Ha", "CHECKLIST_3HA_RUN", {"scenarios.json": "3Ha/scenarios.json"}, "observed.json"),
    "3Hc": ("ProjectTransferCases/test3Hc", "CHECKLIST_3HC_RUN", {
        "scenarios.json": "3Hc/scenarios.json", "source/project.json": "3Hc/project.json",
    }, "observed.json"),
    "4A": ("ObjectCases/testManagedRange", "CHECKLIST_4A_RUN", {"managed-range.json": "4A/managed-range.json"}, "4A-result.json"),
}
PROJECT_CASES = (
    "queue-ready", "taxonomy-remap", "bulk-undo", "search-overview", "localized-counts",
    "active-facets", "epic-proof", "epic-oversized", "epic-concurrent-reference", "scale-history",
)


def dump(path, value):
    with path.open("x", encoding="utf-8") as file:
        json.dump(value, file, sort_keys=True, separators=(",", ":"))
        file.write("\n")


def candidate():
    return subprocess.check_output(
        ["bash", "scripts/service-gates.sh", "--candidate"], cwd=SERVER, text=True, timeout=30,
    ).strip()


def capture_server_source(path, revision):
    runner = (SERVER / "scripts/service-gates.sh").read_text()
    begin = runner.index("source_snapshot() {")
    end = runner.index("\nif [[ ", begin)
    snapshot = runner[begin:end] + '\nsource_snapshot pack "" "$1"\n'
    with path.open("xb") as archive:
        subprocess.run(["bash", "-eu", "-c", snapshot, "--", revision],
                       cwd=SERVER, stdout=archive, check=True, timeout=60)


def fixture_bytes(archive, path):
    name = (FIXTURES / path).relative_to(ROOT).as_posix()
    with archive.extractfile(name) as source:
        return source.read()


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def reference_source_digest():
    paths = subprocess.check_output([
        "git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--",
        "Package.swift", "Package.resolved", f"Tests/{TARGET}", "Sources/ChecklistCore",
        "Sources/ChecklistFileAccess", "Sources/ChecklistProviders", "Packages/ChecklistShared",
        "Sources/ChecklistMCPServer", "Sources/ChecklistIPC", "Sources/ChecklistBridges",
        "Sources/ChecklistLegacyKeychain",
    ], cwd=ROOT, timeout=20).split(b"\0")
    sha = hashlib.sha256()
    for name in sorted(set(paths) - {b""}):
        path = Path(os.fsdecode(name))
        source, staged = ROOT / path, LANE / "src" / path
        if not source.is_file():
            raise ValueError(f"Swift input is missing: {path}")
        expected = digest(source)
        if not staged.is_file() or digest(staged) != expected:
            raise ValueError(f"sync {path} into the fixed Swift lane before running")
        sha.update(len(name).to_bytes(8, "big"))
        sha.update(name)
        sha.update(bytes.fromhex(expected))
    return sha.hexdigest()


def xctest(bundle, case, directory, **variables):
    command = ["/usr/bin/nice", "-n", "15", "/usr/bin/xcrun", "xctest",
               "-XCTest", f"{TARGET}.{case}", str(bundle)]
    started = time.monotonic()
    subprocess.run(command, cwd=LANE / "src", check=True, timeout=180, env={
        "HOME": str(directory), "TMPDIR": str(directory), "PATH": "/usr/bin:/bin", **variables,
    }, stdout=2)
    return {"case": case, "command": command, "wall_seconds": round(time.monotonic() - started, 3)}


def observe(bundle, directory, names, archive):
    result = {}
    receipts = []
    failed = []
    if "3A" in names:
        project = directory / "3A"
        project.mkdir()
        dump(project / "3A.json", [
            {"name": name, "steps": json.loads(fixture_bytes(archive, f"3A/{name}.json"))}
            for name in PROJECT_CASES
        ])
        try:
            receipts.append(xctest(bundle, "ProjectCases/testJSONSelectionDistinguishesNullFromAbsence", project))
            receipts.append(xctest(bundle, "ProjectCases/test3A", project, CHECKLIST_3A_RUN=str(project)))
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
            failed.append("3A")
        else:
            result.update(json.loads((project / "3A-result.json").read_bytes()))
            if set(result) != set(PROJECT_CASES):
                raise ValueError("3A reference did not observe every registered scenario")
    for name in names:
        if name == "3A":
            continue
        case, variable, files, output = INPUTS[name]
        run = directory / name
        run.mkdir()
        for destination, source in files.items():
            path = run / destination
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(fixture_bytes(archive, source))
        try:
            receipts.append(xctest(bundle, case, run, **{variable: str(run)}))
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
            failed.append(name)
            continue
        observation = json.loads((run / output).read_bytes())
        if name == "2D":
            observation = {step["id"]: step["result"] for step in observation["steps"]}
        if not isinstance(observation, dict) or not observation:
            raise ValueError(f"{name} did not produce an observed trace")
        result[name] = observation
    return result, receipts, failed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--group", action="append", choices=["3A", *INPUTS],
                        help="run only these groups and produce partial paired evidence")
    parser.add_argument("--catalog", action="store_true", help="observe the legacy Bridge in process")
    args = parser.parse_args()
    names = list(dict.fromkeys(args.group or ([] if args.catalog else ["3A", *INPUTS])))
    parent = LANE / ".build"
    output = Path(tempfile.mkdtemp(prefix="checklist-3i-swift-receipt-", dir=parent))
    revision = candidate()
    archive = output / "candidate.tar"
    capture_server_source(archive, revision)
    swift_sources = reference_source_digest()
    build = ["/usr/bin/nice", "-n", "15", "/usr/bin/swift", "build",
             "--scratch-path", "../.build", "--target", TARGET, "--disable-automatic-resolution"]
    started = time.monotonic()
    # Link the in-process Bridge into this XCTest product without changing
    # the package manifest. Both targets reuse the fixed build lane.
    bridge_build = None
    if args.catalog:
        maps = LANE / ".build/out/Intermediates.noindex/GeneratedModuleMaps"
        keychain_map = maps / "ChecklistLegacyKeychain.modulemap"
        bridge_build = [*build]
        bridge_build[bridge_build.index(TARGET)] = "ChecklistMCPServer"
        compiler_flags = ["-Xswiftc", "-DCHECKLIST_3I_CATALOG_REFERENCE",
                          "-Xcc", f"-fmodule-map-file={keychain_map}"]
        if keychain_map.is_file():
            bridge_build += compiler_flags
        subprocess.run(bridge_build, cwd=LANE / "src", check=True, timeout=600, stdout=2)
        build += compiler_flags
        for module in ("ChecklistMCPServer", "ChecklistBridges", "ChecklistIPC", "ChecklistLegacyKeychain",
                       "MCP", "Logging", "SystemPackage", "EventSource", "CSystem"):
            build += ["-Xlinker", str(LANE / ".build/debug" / f"{module}.o")]
    subprocess.run(build, cwd=LANE / "src", check=True, timeout=600, stdout=2)
    build_seconds = round(time.monotonic() - started, 3)
    bundle = LANE / ".build/debug" / f"{TARGET}.xctest"
    executable = bundle / "Contents/MacOS" / TARGET
    binary = digest(executable)
    scratch = Path(tempfile.mkdtemp(prefix="checklist-3i-swift-store-", dir=parent))
    try:
        with tarfile.open(archive, "r") as sources:
            result, receipts, failed = observe(bundle, scratch, names, sources)
        if args.catalog:
            catalog_run = scratch / "catalog"
            catalog_run.mkdir()
            receipts.append(xctest(bundle, "CatalogCases/testLegacyBridgeCatalog", catalog_run,
                                   CHECKLIST_3I_CATALOG_RUN=str(catalog_run)))
            states = json.loads((catalog_run / "catalog-states.json").read_bytes())
    finally:
        subprocess.run(["/bin/mv", scratch, Path.home() / ".Trash" / scratch.name],
                       check=True, timeout=20)
    if reference_source_digest() != swift_sources or digest(executable) != binary:
        raise ValueError("Swift inputs or the XCTest executable changed during observation")
    artifact = output / "3A-result.json"  # Name used by the existing service-gate upload.
    dump(artifact, result)
    artifacts = {artifact.name: digest(artifact)}
    if args.catalog:
        catalog_path = output / "catalog.json"
        dump(catalog_path, {"candidate": revision, "transport": "swift-mcp-bridge-in-process",
                            "states": states})
        artifacts[catalog_path.name] = digest(catalog_path)
    def recorded_command(command):
        return [arg.replace(str(ROOT), "$CHECKLIST_REPO") for arg in command] if command else None

    for receipt in receipts:
        receipt["command"] = recorded_command(receipt["command"])
    dump(output / "manifest.json", {
        "candidate": revision, "candidate_archive_sha256": digest(archive), "artifacts": artifacts,
        "target": f"{os.uname().machine}-apple-darwin", "test_sources_sha256": swift_sources,
        "xctest_sha256": binary, "build_command": recorded_command(build),
        "bridge_build_command": recorded_command(bridge_build),
        "build_seconds": build_seconds,
        "runs": receipts, "failed_groups": failed,
    })
    print(output)
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
