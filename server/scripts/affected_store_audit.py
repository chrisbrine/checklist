"""Independent source-derived difftest soundness analyzer for affected_store."""

from collections import defaultdict
from pathlib import PurePosixPath
import re

import affected_inputs
from affected_store import (
    FULL_CATALOG_GATES, STORE_GATE_UMBRELLAS, STORE_RUNTIME, is_store_area,
)

SUB_HARNESS_ENTRIES = {
    "object_lifecycle": "server/crates/checklist-difftest/tests/object_lifecycle/gate.rs",
    "media_intake": "server/crates/checklist-difftest/tests/media_intake/selected.rs",
}
NON_STORE_TARGETS = frozenset({
    "client_protocol", "deployed_edge", "mac_supervisor", "move_export",
    "move_import", "move_verify", "s3_backend", "server_base",
})
CRATE_TOKEN_RE = re.compile(r"\b(checklist_[a-z0-9_]+)\b")
GROUPED_USE_RE = re.compile(
    r"\buse\s+(checklist_(?:api|api_identity|api_objects|api_registry|store_runtime))::\{([^;]+)\}",
)
DIRECT_USE_RE = re.compile(
    r"\b(checklist_(?:api|api_identity|api_objects|api_registry|store_runtime))::([a-z][a-z0-9_]*)\b",
)
MODULE_STORES = {
    "activity": ("activity-service",), "agents": ("agent-service",), "authority": ("authority",),
    "backup_records": ("backup-records", "records-service"), "communication": ("communication-service",),
    "desktop_observations": ("native", "native-service"), "native_handoff": ("native", "native-service"),
    "media_authoring": ("media-authoring", "media-service"), "media_decisions": ("media-decisions", "media-service"),
    "media_intake": ("media-intake", "media-service"), "object_retention": ("backup-records", "records-service"),
    "owner_inbox": ("owner-service",), "owner_settings_slice": ("owner-service", "communication-service"),
    "project_transfer": ("project-transfer", "project-access"), "projects": ("project-access", "project-service"),
    "retention_records": ("retention", "records-service"), "review": ("review-mutations", "review"),
    "source_capture": ("native",), "tickets": ("project-access", "tickets"), "triages": ("project-service", "triage"),
}
API_ONLY_MODULE_STORES = {"triages": ("project-access", "project-service", "triage")}
RUNTIME_DELEGATIONS = tuple(
    (crate, re.compile(pattern), store_only) for crate, pattern, store_only in (
        ("checklist-api-registry", r"\.registry(?:_with_objects|_with_config)?\s*\(|Registry::new", False),
        ("checklist-store-project-access",
         r"\b(?:read_project_resource|write_project_resource|project_operation|run_project_operation|"
         r"run_bound_operation|project_access|ProjectTransfer)\b|"
         r'/v1/projects/[^"\']*/(?:tickets|epics|triages|taxonomy|policy)|'
         r"/v1/workspace/(?:activity|overview)\b|"
         r"/v1/commands/(?:project_create|project_edit|project_archive|project_settings_save|"
         r"task_create|task_edit|task_transition|task_archive|task_link|task_bulk_edit|"
         r"epic_create|epic_edit|epic_delete|status_create|tag_create)", True),
        ("checklist-store-project-service",
         r"\b(?:finish_project_setup|project_setup_challenge|cached_ticket|advance_cache|flush_cache|cache_stats)\b|"
         r"crate::projects::apply", True),
        ("checklist-store-owner-service",
         r"\b(?:owner_settings_slice|owner_inbox|save_with_settings|read_project_settings)\b|\.workflow_read\s*\(|"
         r'/v1/workspace(?:\?|")|/v1/commands/(?:review_prepare|project_workspace_bind|attachment_reference_save|'
         r"source_execution_reveal)|/v1/queries/(?:task_context|review_context|project_settings_get)|"
         r'/v1/projects/[^"\']*/(?:tickets/[^"\']*/context|review-requests/[^"\']*/context)', True),
        ("checklist-store-agent-service",
         r'/v1/agents(?:/roster|/t3|/[^"\']*/overview|/[^"\']*/received|")|'
         r"\b(?:Read::Ticket(?:Key)?|project_ticket|work_support::status)\b|"
         r'/v1/projects/[^"\']*/tickets/(?:\{|[^"\']+(?:"|\?))', True),
        ("checklist-store-native-service",
         r"\b(?:open_delivery_hints|delivery_hint_page|inactive_delivery_hint|check_delivery_hint_transport|"
         r"desktop_lease|desktop_result|desktop_observation|host_delivery_result|native_handoff_worker|"
         r"native_handoff_prepare|native_handoff_observe)\b|"
         r'/v1/host/(?:deliveries/(?:lease|[^"\']+/result)|observations|delivery-hints)|'
         r"/v1/commands/(?:task_handoff_prepare|session_attach_task|codex_thread_start)", True),
        ("checklist-store-activity-service",
         r"\b(?:prepare_event_window|prepare_historical_month|retire_event_month|activity_events|WakeListener)\b|"
         r"/v1/workspace/bootstrap", True),
        ("checklist-store-communication-service",
         r"\b(?:with_pending_notes|record_route_conflict|bounded_inbox|communication_read|communication_write|"
         r"service_status)\b|context_notes::turn|/v1/commands/(?:message_send|message_ack|human_request_)", True),
        ("checklist-store-backup-records",
         r"\b(?:BackupRecords|protect_upgrade|publish_verified_backup|VerifiedBackup|service_backup)\b|"
         r"/v1/commands/backup_create", True),
        ("checklist-store-records-service",
         r"\b(?:BackupRecords|Retention|publish_verified_backup)\b|"
         r'/v1/commands/(?:backup_|task_purge(?:_preview)?|cleanup_job_|storage_missing_|attachment_missing_)|'
         r'"(?:task_purge|task_purge_preview|ticket_cleanup_receipts|backup_create)"', True),
        ("checklist-store-production-service",
         r"\b(?:observe_due_health|production_operation_turn|retention_scan_turn|terminal_media_turn|"
         r"park_media_import|rearm_backup_waiters|service_backup|next_exhausted_backup_create|"
         r"finish_exhausted_backup_create)\b", True),
        ("checklist-store-operations",
         r"\b(?:observe_due_health|production_operation_turn|run_project_operation|run_bound_operation|"
         r"OperationServices|PrivateBinding|PRIVATE_METHODS)\b", True),
        ("checklist-store-media-service",
         r"\b(?:MediaIntake|MediaDecisions|AuthoringAccess|BrowserMedia|browser_media)\b|"
         r"\.(?:write_media|read_media)\s*\(|/v1/(?:commands|queries)/media_", True),
        ("checklist-store-media-intake", r"\b(?:MediaIntake|validate_project_icon)\b", True),
        ("checklist-store-records", r"\bimporter::|\brun_private_operator\b", True),
    )
)
OWNER_TASK_CONTEXT_RE = re.compile(
    r'(?:workflow_read\s*\(\s*&[^,]*owner\.access_token[^)]*"task_context"|'
    r'/v1/queries/task_context[^;]{0,200}owner\.access_token|owner_full_ticket_context)', re.DOTALL,
)
LIVE_SERVER_RE = re.compile(r"\b(?:Assembly::start|Server::start|start_server)\b")
ASYNC_OPERATION_RE = re.compile(
    r'"(?:media_round_delete|task_purge|task_purge_preview|import_commit|backup_create|'
    r'backup_prune|restore_create|restore_preview|operation_wait|operation_get)"|'
    r"/v1/commands/(?:media_round_delete|task_purge|import_commit|backup_create|backup_prune)",
)
INCLUDE_STR_RE = re.compile(r'\binclude_str!\s*\(\s*"([^"]+)"\s*\)')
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


def _record_file_requirements(checkout, dependencies, target, rel, required):
    text = (checkout / rel).read_text(encoding="utf-8", errors="ignore")
    stream = " ".join(affected_inputs.rust_tokens(text))
    for tok in set(CRATE_TOKEN_RE.findall(stream)):
        if (crate := tok.replace("_", "-")) in dependencies:
            required[crate].add(target)
    if rel.endswith(("identity/fixtures.rs", "scenario_support/swift_reference.rs")) or "/identity_support/" in rel:
        return None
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


def independent_required_gates(root, routes):
    """Derive required difftest targets per crate solely from workspace Rust sources."""
    checkout, required = root.parent, defaultdict(set)
    for target, files in compiled_target_files(root, routes).items():
        combined = []
        for rel in files:
            code = _record_file_requirements(checkout, routes.dependencies, target, rel, required)
            if code:
                combined.append(code)
        if target not in NON_STORE_TARGETS and combined:
            merged = "\n".join(combined)
            if LIVE_SERVER_RE.search(merged) and ASYNC_OPERATION_RE.search(merged):
                required["checklist-store-production-service"].add(target)
                required["checklist-store-operations"].add(target)
    for crate in routes.dependencies:
        if is_store_area(crate) and STORE_RUNTIME in routes.package_dependents(crate):
            required[crate].update(FULL_CATALOG_GATES & routes.targets.keys())
    _propagate_non_umbrella_deps(required, routes.dependencies)
    return required
