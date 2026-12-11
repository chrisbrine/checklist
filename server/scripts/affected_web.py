"""Web client affected-check routing split from affected.py."""

WEB_APP_ROOT = "apps/web"
WEB_CORE_PACKAGE = "checklist-web-core"
WEB_GATEWAY_PACKAGE = "checklist-web-gateway"


def cargo_command(command, flags):
    args = ["cargo", command, "--locked", *flags]
    if command == "clippy":
        args.extend(["--", "-D", "warnings"])
    return args


def register_web_gates(assembled_packages, database_url, gate_packages, gate_paths, service_gates):
    gate_packages["browser_reader"] = assembled_packages | {WEB_GATEWAY_PACKAGE}
    gate_paths["browser_reader"] = ("crates/checklist-difftest/tests/identity_support/core.rs",)
    service_gates["browser_reader"] = (database_url,)


def add_web_paths(selection, routes, paths, within):
    remaining = []
    for path in paths:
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
        yield ["node", "--test", "../apps/web/events.test.js"]
