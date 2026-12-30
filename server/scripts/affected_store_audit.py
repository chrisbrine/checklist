"""Independent source-derived difftest soundness analyzer for affected_store."""

from collections import defaultdict
from pathlib import PurePosixPath

import affected_inputs
from affected_store import (
    CATALOG_TRIGGER_PACKAGES, FULL_CATALOG_GATES, STORE_GATE_UMBRELLAS, is_store_area,
)
from affected_store_audit_rules import (
    API_ONLY_MODULE_STORES, ASYNC_OPERATION_RE, CRATE_TOKEN_RE, DIRECT_USE_RE,
    GROUPED_USE_RE, INCLUDE_STR_RE, LIVE_REGISTRY_RE, LIVE_REGISTRY_SURFACES,
    LIVE_SERVER_RE, LIVE_SERVER_SURFACES, MODULE_STORES, NON_STORE_TARGETS,
    OWNER_TASK_CONTEXT_RE, RUNTIME_DELEGATIONS, SUB_HARNESS_ENTRIES,
)

_ITEM_STOP = frozenset({"fn", "struct", "enum", "trait", "impl", "const", "static", "type", "use", ";"})


def _attribute_paths(tokens, start):
    depth, index, attr = 1, start + 2, []
    while index < len(tokens) and depth > 0:
        tok = tokens[index]
        depth += 1 if tok == "[" else (-1 if tok == "]" else 0)
        if depth > 0:
            attr.append(tok)
        index += 1
    paths = [
        value for pos in range(len(attr) - 2)
        if attr[pos:pos + 2] == ["path", "="] and (value := affected_inputs.literal(attr[pos + 2])) is not None
    ]
    return paths, index


def _current_dir(search_dir, mod_stack):
    cur_dir = search_dir
    for _, name, override in mod_stack:
        cur_dir = override if override is not None else cur_dir / name
    return cur_dir


def _handle_mod(checkout, src, search_dir, mod_stack, pending, depth, tokens, index, queue):
    if index + 2 >= len(tokens):
        return
    name, nxt = tokens[index + 1], tokens[index + 2]
    cur_dir = _current_dir(search_dir, mod_stack)
    if nxt == "{":
        mod_stack.append((depth + 1, name, cur_dir / pending[0] if pending else None))
    elif nxt == ";" and pending:
        base = cur_dir if mod_stack else PurePosixPath(src).parent
        for rel_path in pending:
            target = affected_inputs.joined(base, rel_path)
            queue.append((target, PurePosixPath(target).parent))
    elif nxt == ";":
        for cand, use_parent in ((f"{name}.rs", False), (f"{name}/mod.rs", True)):
            joined = affected_inputs.joined(cur_dir, cand)
            if (checkout / joined).is_file():
                path = PurePosixPath(joined)
                queue.append((joined, path.parent if use_parent else path.with_suffix("")))
                break
    pending.clear()


def _enqueue_include(checkout, src, search_dir, tokens, index, queue):
    if tokens[index + 1:index + 3] != ["!", "("] or index + 3 >= len(tokens):
        return
    if (value := affected_inputs.literal(tokens[index + 3])) is not None:
        target = affected_inputs.joined(PurePosixPath(src).parent, value)
        if (checkout / target).is_file():
            queue.append((target, search_dir))


def _scan_module_tokens(checkout, src, search_dir, tokens, queue):
    mod_stack, pending, depth, index = [], [], 0, 0
    while index < len(tokens):
        tok = tokens[index]
        if tok in {"{", "}"}:
            depth += 1 if tok == "{" else -1
            mod_stack[:] = [item for item in mod_stack if item[0] <= depth]
            pending.clear()
        elif tok == "#" and tokens[index + 1:index + 2] == ["["]:
            paths, index = _attribute_paths(tokens, index)
            pending.extend(paths)
            continue
        elif tok == "mod":
            _handle_mod(checkout, src, search_dir, mod_stack, pending, depth, tokens, index, queue)
        elif tok == "include":
            _enqueue_include(checkout, src, search_dir, tokens, index, queue)
        elif tok in _ITEM_STOP:
            pending.clear()
        index += 1


def resolve_compiled_modules(checkout, entry_rel):
    """Resolve Rust files compiled from a Cargo test root via mod, #[path], and include!."""
    seen, queue = set(), [(entry_rel, PurePosixPath(entry_rel).parent)]
    while queue:
        src, search_dir = queue.pop(0)
        full = (checkout / src).resolve()
        if src in seen or not full.is_file():
            continue
        seen.add(src)
        tokens = list(affected_inputs.rust_tokens(full.read_text(encoding="utf-8", errors="ignore")))
        _scan_module_tokens(checkout, src, search_dir, tokens, queue)
    return sorted(seen)


def compiled_target_files(root, routes):
    """Map each difftest target to the exact Rust files it compiles or executes."""
    checkout, result = root.parent, {}
    for target, source in sorted(routes.test_sources.items()):
        files = set(resolve_compiled_modules(checkout, f"{root.name}/{source}"))
        if target in SUB_HARNESS_ENTRIES:
            files.update(resolve_compiled_modules(checkout, SUB_HARNESS_ENTRIES[target]))
        if target == "store_admission" and (base := root / "crates/checklist-store-runtime/src/base/tests").is_dir():
            files.update(f"{root.name}/{p.relative_to(root).as_posix()}" for p in base.rglob("*.rs"))
        result[target] = sorted(files)
    return result


def _grouped_submodules(body):
    depth, item = 0, []
    for char in body:
        if char in {"{", "}"}:
            depth = max(0, depth + (1 if char == "{" else -1))
        elif char == "," and depth == 0:
            if segment := "".join(item).strip():
                yield segment.split("::", 1)[0].split()[0]
            item = []
            continue
        item.append(char)
    if segment := "".join(item).strip():
        yield segment.split("::", 1)[0].split()[0]


def _module_delegated_crates(code):
    crates = set()
    for prefix, submod in DIRECT_USE_RE.findall(code):
        override = API_ONLY_MODULE_STORES if prefix != "checklist_store_runtime" else {}
        crates.update(f"checklist-store-{s}" for s in override.get(submod, MODULE_STORES.get(submod, ())))
    for prefix, body in GROUPED_USE_RE.findall(code):
        override = API_ONLY_MODULE_STORES if prefix != "checklist_store_runtime" else {}
        for submod in _grouped_submodules(body):
            crates.update(f"checklist-store-{s}" for s in override.get(submod, MODULE_STORES.get(submod, ())))
    return crates


def _record_runtime_delegations(dependencies, target, code, required):
    for crate in _module_delegated_crates(code) & dependencies.keys():
        required[crate].add(target)
    store_backed = target not in NON_STORE_TARGETS
    for crate, pattern, store_only in RUNTIME_DELEGATIONS:
        if (store_backed or not store_only) and crate in dependencies and pattern.search(code):
            required[crate].add(target)
    if store_backed and OWNER_TASK_CONTEXT_RE.search(code):
        required["checklist-store-agent-service"].add(target)
        required["checklist-store-communication-service"].add(target)


_SUPPORT_IMPORT_RULES = (
    (
        ("checklist_difftest_support::browser::net", "checklist_difftest_support::browser::{"),
        ("checklist-api", "checklist-api-registry", "checklist-server",
         "checklist-store-runtime", "checklist-store-activity-service"),
    ),
    (
        ("checklist_difftest_support::assembly",),
        ("checklist-api", "checklist-api-registry", "checklist-server"),
    ),
    (
        ("checklist_difftest_support::https", "checklist_difftest_support::browser::caching_fixture"),
        ("checklist-api", "checklist-api-registry"),
    ),
)
_IDENTITY_ACCESS_HINTS = ("identity", "caching_fixture", "browser", "assembly")


def _add_present(required, dependencies, target, crates):
    for crate in crates:
        if crate in dependencies:
            required[crate].add(target)


def _record_support_requirements(dependencies, target, text, required):
    if "checklist_test_pg" in text:
        _add_present(required, dependencies, target, ("checklist-test-pg", "checklist-test-pg-macros"))
    if "checklist_difftest_support" not in text or target in NON_STORE_TARGETS:
        return
    if any(h in text for h in _IDENTITY_ACCESS_HINTS):
        _add_present(required, dependencies, target, ("checklist-store-identity-access",))
    for needles, crates in _SUPPORT_IMPORT_RULES:
        if any(needle in text for needle in needles):
            _add_present(required, dependencies, target, crates)
            break


def _record_file_requirements(checkout, dependencies, target, rel, required):
    text = (checkout / rel).read_text(encoding="utf-8", errors="ignore")
    stream = " ".join(affected_inputs.rust_tokens(text))
    for tok in set(CRATE_TOKEN_RE.findall(stream)):
        if (crate := tok.replace("_", "-")) in dependencies:
            required[crate].add(target)
    _record_support_requirements(dependencies, target, text, required)
    parts = ["\n".join(line for line in text.splitlines() if not line.strip().startswith("//"))]
    for inc in INCLUDE_STR_RE.findall(text):
        if not inc.endswith(".json"):
            continue
        inc_path = (checkout / affected_inputs.joined(PurePosixPath(rel).parent, inc)).resolve()
        if inc_path.is_file():
            parts.append(inc_path.read_text(encoding="utf-8", errors="ignore"))
    code = "\n".join(parts)
    _record_runtime_delegations(dependencies, target, code, required)
    return code


def _propagate_non_umbrella_deps(required, dependencies):
    changed = True
    while changed:
        changed = False
        for crate, targets in list(required.items()):
            if crate in STORE_GATE_UMBRELLAS or not targets:
                continue
            for dep in dependencies.get(crate, ()):
                if is_store_area(dep) and not (targets <= required[dep]):
                    required[dep].update(targets)
                    changed = True


def _add_surfaces(dependencies, target, surfaces, required):
    for surface in surfaces:
        if surface in dependencies:
            required[surface].add(target)


def _record_live_server_requirements(dependencies, target, merged, required):
    if LIVE_SERVER_RE.search(merged):
        _add_surfaces(dependencies, target, LIVE_SERVER_SURFACES, required)
        if ASYNC_OPERATION_RE.search(merged):
            required["checklist-store-production-service"].add(target)
            required["checklist-store-operations"].add(target)
    if LIVE_REGISTRY_RE.search(merged):
        _add_surfaces(dependencies, target, LIVE_REGISTRY_SURFACES, required)


def independent_required_gates(root, routes):
    """Derive required difftest targets per crate solely from workspace Rust sources."""
    checkout, required = root.parent, defaultdict(set)
    for target, files in compiled_target_files(root, routes).items():
        combined = [
            code for rel in files
            if (code := _record_file_requirements(checkout, routes.dependencies, target, rel, required))
        ]
        if target not in NON_STORE_TARGETS and combined:
            _record_live_server_requirements(routes.dependencies, target, "\n".join(combined), required)
    for crate in routes.dependencies:
        if is_store_area(crate) and (CATALOG_TRIGGER_PACKAGES & routes.package_dependents(crate)):
            required[crate].update(FULL_CATALOG_GATES & routes.targets.keys())
    _propagate_non_umbrella_deps(required, routes.dependencies)
    return required
