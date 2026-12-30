"""Web client affected-check routing split from affected.py."""

from pathlib import Path

WEB_APP_ROOT = "apps/web"
# Cases that the web page and the Mac app both run.
WEB_SHARED_CASES = "apps/macos/Tests/Shared"
WEB_CORE_PACKAGE = "checklist-web-core"
WEB_GATEWAY_PACKAGE = "checklist-web-gateway"
TRANSFER_EDGE_PACKAGE = "checklist-transfer-edge"
DEV_FEATURES_PKG = "checklist-dev-features"
DEV_FEATURES_FLAG = f"{DEV_FEATURES_PKG}/difftest-fixture"
WEB_FOLDER = Path(__file__).resolve().parents[2] / WEB_APP_ROOT


# These browser and owner-web reads use the server ingress fixture and the
# gateway contract. TestInputs follows their individual #[path] helpers.
BROWSER_READ = ("activity-service", "project-access")
WEB_DECODERS = (WEB_CORE_PACKAGE, "checklist-api-identity")
BROWSER_GATE_AREAS = {
    "browser_requests": ((WEB_CORE_PACKAGE,), (*BROWSER_READ, "authority", "identity-service", "owner-service",
                               "projects", "review", "review-mutations")),
    "browser_media_review": ((WEB_CORE_PACKAGE, "object_operations", "edge"), (*BROWSER_READ, "media-authoring",
                               "media-decisions", "media-intake", "media-service", "owner-service")),
    "browser_ticket_records": ((WEB_CORE_PACKAGE, "object_operations"), (*BROWSER_READ, "agent-service")),
    "browser_tickets": ((WEB_CORE_PACKAGE,), (*BROWSER_READ, "agent-service", "project-service", "projects")),
    "browser_workspace_overview": (WEB_DECODERS, (*BROWSER_READ, "owner-service", "project-service")),
    "browser_workspace_people": ((WEB_CORE_PACKAGE,), (*BROWSER_READ, "agent-service")),
    "workspace_routes": (WEB_DECODERS, (*BROWSER_READ, "agent-service")),
}
WEB_GATE_STORE_AREAS = {
    **BROWSER_GATE_AREAS,
    "browser_reader": ((), ("activity-service", "project-access", "owner-service")),
    "browser_reader_m2": ((), ("activity-service", "project-access", "project-service", "tickets",
                               "agent-service", "owner-service", "operations")),
    "browser_reader_m3": (("object_operations",), ("activity-service", "media-service", "project-access", "owner-service")),
    "browser_owner_writes": ((), (
        "activity-service", "owner-service", "project-access", "agent-service", "media-service",
        "records-service", "tickets", "communication", "media-decisions", "backup-records",
    )),
}


def web_tests(folder=WEB_FOLDER):
    """Every web test file by its path in the folder. A list by hand forgot some of them (CL-884)."""
    names = sorted(path.relative_to(folder).as_posix() for path in folder.rglob("*.test.js"))
    if not names:
        raise FileNotFoundError(f"no web tests in {folder}")
    return names


def cargo_command(command, flags):
    args = ["cargo", command, "--locked", *flags]
    if command == "clippy":
        args.extend(["--", "-D", "warnings"])
    return args


def unified_cargo_command(command, flags, *, workspace=False, extra_features=()):
    features = ",".join((DEV_FEATURES_FLAG, *extra_features))
    unify = () if workspace else ("-p", DEV_FEATURES_PKG)
    return cargo_command(command, [*flags, *unify, "--features", features])


def register_web_gates(assembled_packages, database_url, gate_packages, gate_paths, service_gates):
    shared_paths = (
        "crates/checklist-difftest/tests/identity_support/core.rs",
        "crates/checklist-difftest/tests/browser_reader/net.rs",
        "crates/checklist-difftest/tests/browser_reader/reader.rs",
        "crates/checklist-difftest/tests/browser_reader/seed.rs",
    )
    for gate in ("browser_reader", "browser_reader_m2", "browser_reader_m3", "browser_owner_writes"):
        gate_packages[gate] = assembled_packages | {WEB_GATEWAY_PACKAGE}
        gate_paths[gate] = shared_paths
        service_gates[gate] = (database_url,)
    gate_packages["browser_reader_m3"].add(TRANSFER_EDGE_PACKAGE)
    gate_packages["browser_owner_writes"].add(TRANSFER_EDGE_PACKAGE)
    for gate in BROWSER_GATE_AREAS:
        gate_packages[gate] = (assembled_packages - {"checklist-client"}) | {WEB_GATEWAY_PACKAGE}
        service_gates[gate] = (database_url,)


def add_web_paths(selection, routes, paths, within):
    remaining = []
    for path in paths:
        if within(path, WEB_SHARED_CASES):
            selection.web_app = True
        if within(path, WEB_APP_ROOT):
            selection.web_app = True
            if WEB_CORE_PACKAGE in routes.dependencies:
                selection.packages.add(WEB_CORE_PACKAGE)
        else:
            remaining.append(path)
    return remaining


def web_commands(selection):
    if not (selection.web_app or WEB_CORE_PACKAGE in selection.packages):
        return
    if selection.mode in ("build", "check"):
        yield cargo_command("check", ["-p", WEB_CORE_PACKAGE, "--target", "wasm32-unknown-unknown"])
    if selection.mode in ("test", "check"):
        # Unlike "node --test", this one fails when a test was skipped.
        runner = f"../{WEB_APP_ROOT}/testing/every-test.js"
        yield ["node", runner, *(f"../{WEB_APP_ROOT}/{name}" for name in web_tests())]
