"""Web client affected-check routing split from affected.py (CL-1017 file-level JS/CSS/HTML graph)."""

from pathlib import Path
import re

WEB_APP_ROOT = "apps/web"
# Cases that the web page and the Mac app both run.
WEB_SHARED_CASES = "apps/macos/Tests/Shared"
WEB_CORE_PACKAGE = "checklist-web-core"
WEB_GATEWAY_PACKAGE = "checklist-web-gateway"
TRANSFER_EDGE_PACKAGE = "checklist-transfer-edge"
DEV_FEATURES_PKG = "checklist-dev-features"
DEV_FEATURES_FLAG = f"{DEV_FEATURES_PKG}/difftest-fixture"
WEB_FOLDER = Path(__file__).resolve().parents[2] / WEB_APP_ROOT

# Shared entrypoints, stylesheet, manifest, packagers, and core browser/Wasm test harnesses
# safely trigger the entire web test suite.
FULL_SUITE_WEB_FILES = frozenset({
    "asset_manifest.py",
    "build.sh",
    "bundle_web.py",
    "index.html",
    "main.js",
    "manifest.webmanifest",
    "style.css",
    "tokens.css",
    "testing/browser-pool-host.js",
    "testing/browser-pool.js",
    "testing/browser.js",
    "testing/every-test.js",
    "testing/web-core.js",
})

_JS_COMMENT_RE = re.compile(
    r"""("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`)|//[^\n]*|/\*[\s\S]*?\*/"""
)
_JS_IDENT = r"[A-Za-z_$][\w$]*"
_JS_CLAUSE = rf"(?:\{{[^}}]*\}}|\*(?:\s+as\s+{_JS_IDENT})?|{_JS_IDENT})"
_JS_IMPORT_FROM_RE = re.compile(
    rf"""\b(?:import|export)\s+(?:type\s+)?{_JS_CLAUSE}(?:\s*,\s*{_JS_CLAUSE})?\s+from\s*['"]([./][^'"]+)['"]""",
    re.DOTALL,
)
_JS_DIRECT_RE = re.compile(r"""\b(?:import\s*(?:\(\s*)?|new\s+URL\s*\(\s*)['"]([./][^'"]+)['"]""")
_CSS_IMPORT_RE = re.compile(r"""@import\s+(?:url\(\s*)?['"](\.?/?[^'"#?]+\.css)['"]""")
_HTML_ASSET_RE = re.compile(r"""\b(?:src|href)\s*=\s*['"](\.?/?[^'"#?]+\.(?:js|mjs|css|html))['"]""")
_PROD_ASSET_RE = re.compile(r"""['"`\}]((?:\.?\.?/)?(?:[A-Za-z0-9_.-]+/)*[A-Za-z0-9_.-]+\.(?:css|html))['"`]""")
_TEST_ASSET_RE = re.compile(r"""['"`\}]((?:\.?\.?/)?(?:[A-Za-z0-9_.-]+/)*[A-Za-z0-9_.-]+\.(?:js|mjs|css|html))['"`]""")
_LOAD_LIST_RE = re.compile(r"""\bload\s*\(\s*\[([^\]]+)\]""", re.DOTALL)
_QUOTED_STEM_RE = re.compile(r"""['"]([A-Za-z0-9_.-]+)['"]""")
_REPO_JS_INVARIANT_TESTS = ("asset-manifest.test.js", "requests.test.js")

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


def _resolve_relative_asset(folder, source, spec, *, allow_root_bare=False):
    clean = spec.split("?", 1)[0].split("#", 1)[0]
    if not clean or clean.startswith(("http:", "https:", "data:")):
        return None
    root = folder.resolve()
    bases = [folder] if clean.startswith("/") else [(folder / source).parent]
    if allow_root_bare and not clean.startswith((".", "/")):
        bases.append(folder)
    for base in bases:
        candidate = (base / clean.lstrip("/")).resolve()
        if candidate.is_relative_to(root) and candidate.is_file():
            return candidate.relative_to(root).as_posix()
    return None


def _js_specs(rel, text):
    clean = _JS_COMMENT_RE.sub(lambda m: m.group(1) or " ", text)
    specs = [
        *_JS_IMPORT_FROM_RE.findall(clean),
        *_JS_DIRECT_RE.findall(clean),
        *_HTML_ASSET_RE.findall(text),
    ]
    if rel.endswith(".test.js") or rel.startswith("testing/"):
        specs.extend(_TEST_ASSET_RE.findall(text))
        for block in _LOAD_LIST_RE.findall(clean):
            specs.extend(f"/{stem}.js" for stem in _QUOTED_STEM_RE.findall(block))
    else:
        specs.extend(_PROD_ASSET_RE.findall(text))
    return specs


def _file_dependencies(folder, rel):
    path = folder / rel
    if not path.is_file():
        return set()
    text = path.read_text(encoding="utf-8", errors="ignore")
    suffix = path.suffix.lower()
    if suffix in (".js", ".mjs"):
        specs, allow_bare = _js_specs(rel, text), True
    elif suffix == ".css":
        specs, allow_bare = _CSS_IMPORT_RE.findall(text), False
    elif suffix == ".html":
        specs, allow_bare = _HTML_ASSET_RE.findall(text), True
    else:
        return set()
    return {
        resolved
        for spec in specs
        if (resolved := _resolve_relative_asset(folder, rel, spec, allow_root_bare=allow_bare))
        is not None
        and resolved != rel
    }


def _web_reverse_graph(folder):
    rdeps = {}
    for path in folder.rglob("*"):
        if not path.is_file() or path.suffix.lower() not in (".js", ".mjs", ".css", ".html"):
            continue
        rel = path.relative_to(folder).as_posix()
        for dep in _file_dependencies(folder, rel):
            rdeps.setdefault(dep, set()).add(rel)
    return rdeps


def _reverse_closure(start, rdeps):
    seen, stack = set(), [start]
    while stack:
        cur = stack.pop()
        if cur in seen:
            continue
        seen.add(cur)
        stack.extend(rdeps.get(cur, ()))
    return seen


def _matching_browser_tests(affected_files, browser_tests):
    stems = {
        Path(rel).stem
        for rel in affected_files
        if rel != "main.js" and not rel.startswith("testing/") and ".test." not in rel
    }
    matched = set()
    for test in browser_tests:
        bstem = Path(test).name.removesuffix("-browser.test.js")
        for stem in stems:
            if stem == bstem or stem.startswith(f"{bstem}-") or bstem.startswith(f"{stem}-"):
                matched.add(test)
                break
    return matched


def _repo_invariant_tests(rel, folder):
    if not (rel.endswith(".js") and "/" not in rel):
        return ()
    return tuple(name for name in _REPO_JS_INVARIANT_TESTS if (folder / name).is_file())


def _tests_for_web_file(rel, folder, rdeps, browser_tests):
    if rel.endswith(".test.js"):
        return {node for node in _reverse_closure(rel, rdeps) if node.endswith(".test.js")}
    if Path(rel).suffix.lower() not in (".js", ".mjs", ".css", ".html") and rel not in rdeps:
        return None
    closure = _reverse_closure(rel, rdeps)
    hits = {node for node in closure if node.endswith(".test.js")}
    hits.update(_matching_browser_tests(closure, browser_tests))
    if not hits:
        return None
    hits.update(_repo_invariant_tests(rel, folder))
    return hits


def affected_web_tests(changed_paths, folder=WEB_FOLDER, *, rdeps=None):
    """Return `(is_full_suite, sorted_test_paths)` for changed paths under `apps/web`."""
    all_tests = web_tests(folder)
    browser_tests = [name for name in all_tests if name.endswith("-browser.test.js")]
    prefix = f"{WEB_APP_ROOT}/"
    rels = [path.removeprefix(prefix) for path in changed_paths]
    if not rels or any(rel in FULL_SUITE_WEB_FILES or not (folder / rel).is_file() for rel in rels):
        return True, all_tests

    if rdeps is None:
        rdeps = _web_reverse_graph(folder)
    selected = set()
    for rel in rels:
        hits = _tests_for_web_file(rel, folder, rdeps, browser_tests)
        if hits is None:
            return True, all_tests
        selected.update(hits)

    ordered = sorted(selected)
    return ordered == all_tests, ordered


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
        "crates/checklist-difftest-support/src/identity",
        "crates/checklist-difftest-support/src/browser",
        "crates/checklist-difftest/tests/browser_support",
    )
    for gate in ("browser_reader", "browser_reader_m2", "browser_reader_m3", "browser_owner_writes"):
        gate_packages[gate] = assembled_packages | {WEB_GATEWAY_PACKAGE}
        gate_paths[gate] = shared_paths
        service_gates[gate] = (database_url,)
    gate_packages["browser_reader_m3"].add(TRANSFER_EDGE_PACKAGE)
    gate_packages["browser_owner_writes"].add(TRANSFER_EDGE_PACKAGE)
    for gate in BROWSER_GATE_AREAS:
        gate_packages[gate] = (assembled_packages - {"checklist-client"}) | {WEB_GATEWAY_PACKAGE}
        gate_paths[gate] = shared_paths
        service_gates[gate] = (database_url,)


def add_web_paths(selection, routes, paths, within):
    remaining = []
    for path in paths:
        if within(path, WEB_SHARED_CASES):
            selection.web_app = True
            selection.web_all = True
        if within(path, WEB_APP_ROOT):
            selection.web_app = True
            selection.web_paths.add(path)
            if WEB_CORE_PACKAGE in routes.dependencies:
                selection.packages.add(WEB_CORE_PACKAGE)
        else:
            remaining.append(path)
    return remaining


def web_commands(selection, folder=WEB_FOLDER):
    if not (selection.web_app or WEB_CORE_PACKAGE in selection.packages):
        return
    if selection.mode in ("build", "check"):
        yield cargo_command("check", ["-p", WEB_CORE_PACKAGE, "--target", "wasm32-unknown-unknown"])
    if selection.mode in ("test", "check"):
        # Unlike "node --test", this one fails when a test was skipped.
        runner = f"../{WEB_APP_ROOT}/testing/every-test.js"
        if selection.workspace or selection.web_all or not selection.web_paths:
            yield ["node", runner, *(f"../{WEB_APP_ROOT}/{name}" for name in web_tests(folder))]
            return
        full, tests = affected_web_tests(selection.web_paths, folder)
        if full:
            yield ["node", runner, *(f"../{WEB_APP_ROOT}/{name}" for name in tests)]
        else:
            yield ["node", runner, "--subset", *(f"../{WEB_APP_ROOT}/{name}" for name in tests)]
