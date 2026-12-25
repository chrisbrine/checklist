"""Python script-test routing for server/scripts, split from affected.py.

A changed path directly under scripts/ selects the unittest files that cover
it. A changed difftest source or crate manifest selects the test that holds the
gate ownership of affected_store.py against both (CL-885). Script changes add no Cargo package and no service gate. Each selected
file runs with `unittest discover -s scripts`, which puts scripts/ on the
import path (several tests import their sibling modules by name).
"""

from pathlib import Path, PurePosixPath

SCRIPTS = "scripts"
SERVER = Path(__file__).resolve().parent.parent
SERVICE_GATE_TESTS = (
    "test_service_gates",
    "test_service_gates_audit",
    "test_service_gates_audit_safety",
    "test_service_gates_caps",
    "test_service_gates_cleanup",
    "test_service_gates_inventory",
    "test_service_gates_pg_tools",
    "test_service_gates_plan",
    "test_service_gates_slow_cleanup",
    "test_service_gates_trash",
)
AUDIT_TESTS = ("test_service_gates_audit", "test_service_gates_audit_safety")
OWNERSHIP_TEST = "test_affected_store"
HEAVY_TESTS = ("test_heavy_job",)
BUDGET_TESTS = ("test_heavy_job", "test_disposable_caps")
# Scripts whose tests are not named test_<stem>.py, or that more tests read.
SCRIPT_TESTS = {
    "heavy-job": HEAVY_TESTS,
    "heavy_job.py": HEAVY_TESTS,
    "heavy_pressure.py": HEAVY_TESTS,
    "heavy_deploy.py": HEAVY_TESTS,
    "heavy_budget.py": BUDGET_TESTS,
    "heavy_budget.json": BUDGET_TESTS,
    "disposable_caps.py": ("test_disposable_caps", "test_service_gates_caps"),
    "fixture_db_cleanup.py": ("test_fixture_db_cleanup", "test_service_gates_caps"),
    "service-gates-remote.sh": (*SERVICE_GATE_TESTS, "test_affected_service_gates"),
    "service-gates.sh": (*SERVICE_GATE_TESTS, "test_affected_service_gates"),
    "service-gates-rust.Dockerfile": AUDIT_TESTS,
    "service_gates_audit.py": AUDIT_TESTS,
    "service_gates_audit_io.py": AUDIT_TESTS,
    "service_gates_plan.py": ("test_service_gates_plan", "test_service_gates_slow_cleanup"),
    "service_gates_trash.py": (
        *SERVICE_GATE_TESTS,
        "test_affected_inputs",
        "test_retire_test_builds",
        "test_sqlx_watch",
    ),
}


def tests_for_script(name, existing):
    """Return the test module names for one file name directly under scripts/."""
    stem = PurePosixPath(name).stem
    if name in SCRIPT_TESTS:
        chosen = SCRIPT_TESTS[name]
    elif name.startswith("test_") and name.endswith(".py"):
        chosen = (stem,)
    elif name.startswith("affected"):
        chosen = tuple(test for test in existing if test.startswith("test_affected"))
        if name == "affected.sh":
            chosen += ("test_retire_test_builds",)
    else:
        chosen = (f"test_{stem.replace('-', '_')}",)
    return {test for test in chosen if test in existing}


def changes_gate_ownership(parts):
    """A difftest source or a crate manifest can add a target, a use or an edge that affected_store.py must know."""
    return parts[:1] == ("crates",) and (
        (len(parts) == 3 and parts[2] == "Cargo.toml")
        or (parts[1:3] == ("checklist-difftest", "tests") and parts[-1].endswith(".rs"))
    )


def script_tests(root, paths):
    """Return the sorted test modules selected by paths relative to server/."""
    names = [parts[1] for parts in (PurePosixPath(path).parts for path in paths) if len(parts) == 2 and parts[0] == SCRIPTS]
    if not names:
        return []
    existing = {path.stem for path in Path(root, SCRIPTS).glob("test_*.py")}
    return sorted(set().union(*(tests_for_script(name, existing) for name in names)))


def add_script_paths(selection, paths, root):
    """Record script tests on the selection; every path still goes to the Rust routes."""
    selection.script_tests.update(script_tests(SERVER, paths))
    # That test reads this workspace, so it tells nothing about a plan of another one.
    if Path(root) == SERVER and any(changes_gate_ownership(PurePosixPath(path).parts) for path in paths):
        selection.script_tests.add(OWNERSHIP_TEST)
    return paths


def script_commands(selection):
    if selection.mode not in ("test", "check"):
        return
    for test in sorted(selection.script_tests):
        yield ["python3", "-B", "-m", "unittest", "discover", "-s", SCRIPTS, "-p", f"{test}.py"]


def only_script_commands(commands):
    """True when a plan runs only script tests (or nothing), so it needs no Rust source audit."""
    return all(command[:2] == ["python3", "-B"] for command in commands)
