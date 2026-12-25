"""Cargo reverse-dependency and store-area gate routing for affected.py."""

from pathlib import Path

from affected_store_passes import PASS_GATE_SPECS

STORE_FACADE = "checklist-store"
STORE_PREFIX = f"{STORE_FACADE}-"
STORE_CORE = "checklist-store-core"
STORE_MIGRATIONS = "checklist-store-migrations"
STORE_RUNTIME = "checklist-store-runtime"
STORE_FOUNDATION = frozenset({
    STORE_CORE, STORE_MIGRATIONS, STORE_RUNTIME,
    "checklist-store-admission", "checklist-store-events", "checklist-store-identity",
})
# Cross-area dispatch and runtime facades. Package builds/tests propagate
# through all Cargo reverse-dependents, while area store crates match difftest
# gates through non-umbrella dependencies instead of fanning out to every gate.
STORE_GATE_UMBRELLAS = frozenset({
    "checklist-store-identity-service", "checklist-store-identity-access", STORE_RUNTIME,
    "checklist-api-identity", "checklist-api-objects", "checklist-api-backup",
    "checklist-api-catalog", "checklist-api-registry-core", "checklist-api-commands",
    "checklist-api-commands-work", "checklist-api-reads", "checklist-api-reads-workflow",
    "checklist-api-mcp", "checklist-api", "checklist-api-registry",
    "checklist-server", "checklist-difftest",
})
FULL_CATALOG_GATES = frozenset({"catalog", "catalog_scoped"})

# (base_group, extra_non_store_keys_or_crates, store_area_suffixes)
STORE_GATE_SPECS = {
    "deployed_edge": (None, ("edge", "checklist-api", "checklist-server"), ()),
    "mac_supervisor": (None, (), ()),
    "assembly": ("identity", ("difftest", "checklist-client", "object_operations", "edge"), ()),
    "store_admission": (None, (STORE_CORE, STORE_MIGRATIONS, STORE_RUNTIME, "checklist-quality-compiler"), (
        "admission", "events", "activity-service", "backup-records", "records-service",
        "production-service", "project-service", "owner-service", "communication-service",
    )),
    "identity": ("registry", ("object_operations",), (
        "project-transfer", "project-access", "backup-records", "records-service",
        "activity-service", "communication-service",
    )),
    "harness": ("registry", ("difftest",), ("owner", "owner-service", "communication-service")),
    "owner_slice": ("registry", (), ("owner", "owner-service", "communication-service")),
    "automatic_machine_host": ("registry", (), (
        "native", "native-service", "agent-service", "activity-service",
    )),
    "existing_machine_host": ("registry", (), ("native", "agent-service", "activity-service")),
    "existing_machine_grants": ("registry", (), ("native", "project-access", "activity-service")),
    "physical_host_enrollment": ("registry", (), ("native",)),
    "catalog": ("asm_native", (), ()),
    "catalog_scoped": ("assembled", ("checklist-cli", "object_operations", "edge"), ()),
    "mcp_error_recovery": ("registry", ("checklist-client",), (
        "tickets", "authority", "communication", "communication-service", "activity",
        "activity-service", "project-service", "project-access", "owner-service",
        "backup-records", "records-service", "cursors",
    )),
    "pass31": ("registry", ("checklist-client",), ("projects", "tickets", "triage", "authority", "activity", "activity-service", "agent-service", "project-service", "owner-service", "communication-service")),
    "pass32": ("registry", ("checklist-client",), ("routing", "communication", "communication-service", "activity", "activity-service", "agent-service", "native-service", "owner-service", "project-service")),
    "pass33": ("registry", ("checklist-client",), ("projects", "tickets", "triage", "routing", "communication", "communication-service", "activity-service", "agent-service", "authority", "owner-service", "project-service", "review-mutations")),
    "pass34": ("registry", ("checklist-client", "object_operations", "edge"), ("projects", "tickets", "triage", "authority", "review", "review-mutations", "communication", "communication-service", "activity-service", "agent-service", "owner-service", "project-service", "project-access", "records-service", "retention", "retention-effects", "operations", "production-service", "media-intake", "media-service")),
    "pass35": ("assembled", ("checklist-api-base", "checklist-api-objects", "object_operations", "checklist-client-transport", "checklist-cli-container-relay", "edge"), ("admission", "authority", "communication-service", "identity-service", "identity-access", "media-intake", "media-service", "native", "owner", "production-service", "project-access", "retention", "retention-effects", "records-service", "review", "review-mutations", "tickets", "triage", "project-service", "activity-service")),
    "pass36_skill_catalog": ("registry", ("checklist-client", "checklist-client-transport", "object_operations", "edge"), ("activity-service", "agent-service", "authority", "backup-records", "communication-service", "media-intake", "media-service", "native", "owner", "project-service", "records-service", "retention", "retention-effects", "review", "review-mutations", "tickets", "triage")),
    "pass36_worker_resume": ("registry", ("checklist-client", "object_operations", "edge"), ("activity-service", "agent-service", "authority", "communication-service", "media-intake", "media-service", "native", "owner", "project-service", "retention", "retention-effects", "review", "review-mutations", "tickets", "triage")),
    "pass36_host_delivery": ("assembled", ("checklist-client", "checklist-client-transport"), ("activity-service", "agent-service", "authority", "communication-service", "native", "native-service", "owner", "retention", "retention-effects", "review", "review-mutations", "tickets", "triage")),
    "pass36_triage_handoff": ("registry", ("checklist-client", "checklist-client-transport", "object_operations", "edge"), ("activity-service", "agent-service", "authority", "communication-service", "media-intake", "media-service", "native", "owner", "project-service", "retention", "retention-effects", "review", "review-mutations", "tickets", "triage")),
    "scenarios": ("assembled", ("checklist-cli", "object_operations", "edge"), (
        "tickets", "triage", "authority", "review", "review-mutations", "communication",
        "communication-service", "media-authoring", "media-decisions", "media-intake",
        "media-service", "backup-records", "records", "records-service", "retention",
        "production-service", "native-service", "project-access", "owner-service", "agent-service",
    )),
    "workflow_effort": ("registry", ("checklist-client", "object_operations", "edge"), ("tickets", "triage", "authority", "review", "review-mutations", "communication", "communication-service", "activity", "activity-service", "project-service", "project-access", "owner-service", "media-service")),
    "workflow_effort_compare": ("registry", ("checklist-client", "object_operations", "edge"), ("tickets", "triage", "authority", "review", "review-mutations", "communication", "communication-service", "activity", "activity-service", "agent-service", "project-service", "project-access", "owner-service", "media-service")),
    "parity_projects": ("asm_native", (), (
        "tickets", "project-service", "project-access", "owner", "owner-service",
        "agent-service", "production-service",
    )),
    "parity_workflow": ("asm_native", (), (
        "tickets", "triage", "authority", "review", "review-mutations",
        "communication", "communication-service", "project-access", "owner-service",
        "agent-service", "operations",
    )),
    "parity_communication": ("asm_native", (), (
        "communication", "communication-service", "activity", "activity-service",
        "project-access", "owner-service", "agent-service", "native-service",
    )),
    "parity_media": ("asm_native", (), (
        "media-authoring", "media-decisions", "media-intake", "media-inspection", "media-service",
        "project-access", "owner-service", "agent-service", "production-service", "records-service",
    )),
    "parity_storage": ("asm_native", ("object_recovery",), (
        "backup-records", "records", "records-service", "retention", "retention-effects",
        "project-transfer", "operations", "production-service", "media-authoring",
        "media-decisions", "media-service", "project-access", "owner-service", "agent-service",
    )),
    "parity_storage_access": ("asm_native", (), (
        "backup-records", "records-service", "retention", "production-service",
    )),
    "parity_streams": ("asm_native", (), (
        "activity", "activity-service", "communication", "communication-service", "project-access",
    )),
    "projects": ("registry", (), (
        "tickets", "project-service", "project-access", "owner-service", "agent-service",
        "activity-service", "operations",
    )),
    "event_fences": ("registry", (), (
        "events", "project-access", "communication-service", "project-service",
        "activity-service", "owner-service", "agent-service", "communication", "tickets", "projects",
    )),
    "large_board": ("registry", ("checklist-server",), ("activity-service", "project-access")),
    "ticket_context_parity": ("registry", ("object_operations",), (
        "tickets", "project-service", "project-access", "owner-service", "agent-service",
        "review", "review-mutations", "communication", "communication-service", "activity",
    )),
    "triages": ("registry", (), (
        "triage", "tickets", "project-service", "project-access", "owner-service", "agent-service", "operations", "projects",
    )),
    "authority": ("registry", ("checklist-client",), (
        "authority", "tickets", "triage", "review", "review-mutations", "communication",
        "communication-service", "activity-service", "project-service", "project-access",
    )),
    "review": ("registry", (), (
        "review", "review-mutations", "authority", "triage", "tickets",
        "project-service", "project-access", "owner-service",
    )),
    "review_prepare_parity": ("registry", (), (
        "review", "review-mutations", "authority", "tickets",
        "owner-service", "agent-service", "project-service",
    )),
    "owner_attempt_policy_parity": ("registry", (), (
        "authority", "review", "review-mutations", "owner", "owner-service",
        "communication-service", "project-service",
    )),
    "communication": ("registry", ("checklist-client",), (
        "communication", "communication-service", "activity-service", "project-service",
    )),
    "activity": ("registry", (), ("activity", "activity-service", "communication", "communication-service", "project-service")),
    "media_authoring": ("registry", (), (
        "media-authoring", "media-service", "project-access", "activity-service", "operations",
    )),
    "media_intake": ("registry", ("object_operations", "edge", "checklist-quality-compiler"), (
        "media-authoring", "media-intake", "media-inspection", "media-service", "activity-service",
    )),
    "media_decisions": ("api", (), (
        "media-authoring", "media-decisions", "media-intake", "media-service", "activity-service", "retention-effects",
    )),
    "media_decisions_terminal": ("registry", (), (
        "media-authoring", "media-decisions", "media-service", "production-service", "admission", "project-access", "retention-effects",
    )),
    "media_example_read_parity": ("registry", ("object_operations",), (
        "media-authoring", "media-intake", "media-service",
    )),
    "media_projection_parity": ("registry", (), (
        "media-authoring", "media-decisions", "media-service", "activity-service",
    )),
    "media_schema_contract": ("registry", ("checklist-client",), (
        "media-authoring", "media-decisions", "media-intake", "media-service",
    )),
    "backup_records": ("registry", ("checklist-server",), (
        "backup-records", "records", "records-service", "production-service", "communication-service",
    )),
    "backup_attention_parity": ("registry", (), ("backup-records", "records-service", "production-service")),
    "storage_catalog_settlement": ("registry", ("object_operations",), (
        "backup-records", "records-service", "retention", "activity-service",
    )),
    "storage_incomplete_retirement": ("registry", (), ("backup-records", "records-service", "production-service")),
    "storage_projection_parity": ("registry", (), (
        "backup-records", "records-service", "retention", "owner-service", "project-access",
    )),
    "retention_records": ("registry", (), (
        "retention", "retention-effects", "records-service", "production-service", "project-access",
    )),
    # CL-696/CL-698: the indexed storage-job match and worker reads, from the admission
    # and retention SQL they include; the identity fixture brings the registry, as for
    # retention_records.
    "retention_job_scope": ("registry", (), (
        "admission", "retention", "backup-records", "records-service", "activity", "activity-service", "communication",
    )),
    # CL-712/CL-714/CL-717: reference-layout oracle, routed job wakeups and workload budgets.
    "job_wakeups": (None, (STORE_CORE, STORE_MIGRATIONS, STORE_RUNTIME, "checklist-api-registry"), ("admission", "production-service")),
    "reference_layout": ("registry", (), ("cursors", "projects", "queues", "routing")),
    "workload_budgets": ("registry", ("object_operations", "object_recovery"), ("admission", "projects", "tickets", "project-service", "activity-service", "retention", "retention-effects", "backup-records", "production-service", "authority", "communication-service", "native", "owner", "owner-service", "project-access", "review", "review-mutations")),
    # CL-682: opt-in purge fence measurements over the retention SQL and runtime fence.
    "retention_measure": ("registry", (), (
        "retention", "runtime", "activity", "activity-service", "backup-records", "communication",
        "records-service",
    )),
    "project_transfer": ("registry", (), (
        "project-transfer", "project-access", "records", "activity-service",
    )),
    "object_lifecycle": ("registry", ("checklist-api-objects", "object_operations", "edge"), ()),
    "upload_reconcile": ("registry", ("object_operations", "edge"), ("native", "admission", "projects", "events", "activity", "activity-service", "communication")),
    "object_retention": ("registry", (
        "checklist-api-backup", "object_operations", "object_recovery", "checklist-object-delta", "checklist-server"), (
        "backup-records", "records-service", "retention", "retention-effects", "production-service")),
    # CL-844: round_files.rs drives a whole media round, so this one also needs the media and project areas (CL-885).
    "backup_capture": ("registry", (
        "checklist-api-backup", "object_operations", "object_recovery", "checklist-object-delta", "checklist-server"), (
        "backup-records", "records-service", "retention", "retention-effects", "production-service", "activity-service",
        "media-authoring", "media-decisions", "media-intake", "media-service", "operations", "project-access", "project-transfer")),
    "incremental_backups": ("registry", ("checklist-api-backup", "object_operations", "object_recovery", "checklist-object-delta"), (
        "activity-service", "backup-records", "records-service", "retention", "retention-effects",
    )),
    "attachment_read_replay": ("api", ("checklist-api-objects", "object_operations"), ("records-service", "retention-effects")),
    "upload_reissue_parity": ("registry", ("object_operations",), ("media-intake", "media-service")),
    "move_import": ("identity", ("checklist-api-registry", "checklist-cli", "cli_move"), ("records", "activity", "activity-service", "media-decisions")),
    "move_verify": ("identity", ("checklist-cli", "cli_move"), ("records",)),
    "native_capture": ("asm_native", (), ("native", "native-service", "authority", "project-access", "owner-service")),
    "native_cli": ("asm_native", (), ("native", "native-service", "agent-service", "project-access", "owner-service")),
    "native_desktop": ("registry", ("checklist-cli", "native", "checklist-client", "checklist-server"), (
        "native", "native-service", "agent-service", "project-access", "activity-service",
    )),
    "native_handoff": ("registry", ("checklist-cli", "native", "checklist-client"), (
        "native", "native-service", "agent-service", "communication-service", "project-access",
        "activity-service",
    )),
    "native_t3": ("asm_native", (), ("native", "agent-service")),
    "compact_lists": ("registry", ("checklist-client",), (
        "projects", "tickets", "triage", "project-service", "project-access", "agent-service",
        "activity", "activity-service", "backup-records", "records-service",
    )),
    "ticket_search": ("registry", ("checklist-client",), (
        "projects", "project-service", "project-access", "agent-service", "activity-service",
    )),
    "native_container": ("registry", ("checklist-client", "object_operations"), (
        "native", "native-service", "agent-service", "activity-service",
        "communication-service", "owner-service", "project-access",
    )),
    **dict.fromkeys(("native_proof_level", "proof_fix8_machine_fence"), ("registry", (), ("native", "native-service", "activity-service"))),
    "conversation_proof": ("registry", ("checklist-client",), (
        "native", "native-service", "activity-service", "communication-service",
    )),
    "proof_fix8_sender_notice": ("registry", (), (
        "native", "native-service", "communication-service", "activity-service",
    )),
    "provider_operability": ("registry", (), (
        "native", "native-service", "activity", "operations", "production-service", "project-access",
    )),
    "owner_agents": ("registry", (), (
        "agent-service", "native-service", "activity", "activity-service", "communication",
    )),
    "owner_agent_roster": ("registry", (), ("agent-service", "native", "native-service", "activity-service")),
    "owner_inbox": ("registry", (), (
        "owner", "owner-service", "media-authoring", "media-service", "communication-service",
    )),
    "owner_workspace_binding": ("registry", ("difftest",), (
        "owner", "owner-service", "native", "project-access",
    )),
    "workspace_projection_parity": ("registry", (), (
        "owner-service", "project-service", "project-access", "activity-service",
    )),
    # CL-638: unit tests of the catalog comparison rules in checklist-domain.
    "catalog_discovery": (None, ("checklist-domain",), ()),
    # CL-638: the gate inventory reads the production source of every server crate
    # (tests/rule_gate_inventory/source.rs); register_store_gates adds every crate.
    "rule_gate_inventory": (None, ("checklist-domain", "checklist-wire"), ()),
    **PASS_GATE_SPECS,
}
WEB_GATE_STORE_AREAS = {
    "browser_reader": ((), ("activity-service", "project-access", "owner-service")),
    "browser_reader_m2": ((), ("activity-service", "project-access", "project-service", "tickets",
                               "agent-service", "owner-service", "operations")),
    "browser_reader_m3": (("object_operations",), ("activity-service", "media-service", "project-access", "owner-service")),
    "browser_owner_writes": ((), (
        "activity-service", "owner-service", "project-access", "agent-service", "media-service",
        "records-service", "tickets", "communication", "media-decisions", "backup-records",
    )),
}


def is_store_area(package):
    return bool(package) and package.startswith(STORE_PREFIX) and package not in STORE_GATE_UMBRELLAS


def reverse_dependents(changed, dependencies):
    affected = set(changed)
    while True:
        new = {name for name, deps in dependencies.items() if deps & affected} - affected
        if not new:
            return affected
        affected.update(new)


def gate_dependents(changed, dependencies):
    if not changed:
        return set()
    if is_store_area(changed):
        scoped = {
            name: deps
            for name, deps in dependencies.items()
            if name not in STORE_GATE_UMBRELLAS
        }
        return reverse_dependents({changed}, scoped)
    return reverse_dependents({changed}, dependencies)


def _expand_tokens(tokens, packages):
    expanded = set()
    for token in tokens:
        value = packages.get(token, token)
        if isinstance(value, str):
            expanded.add(value)
        else:
            expanded.update(value)
    return expanded


def register_store_gates(gate_packages, packages):
    """Register store-area ownership for differential test targets."""
    groups = {
        **packages,
        "asm_native": packages["assembled"] | {
            "checklist-cli", *packages["native"], packages["object_operations"], packages["edge"],
        },
    }
    for gate, (base, extras, areas) in STORE_GATE_SPECS.items():
        owners = set(groups[base]) if base else set()
        owners.update(_expand_tokens(extras, groups))
        owners.update(f"{STORE_PREFIX}{area}" for area in areas)
        gate_packages[gate] = owners
    # rule_gate_inventory reads every server crate's production source (source.rs).
    crates = Path(__file__).resolve().parents[1] / "crates"
    gate_packages["rule_gate_inventory"].update(
        p.name for p in crates.iterdir()
        if (p / "Cargo.toml").is_file() and p.name not in {"checklist-difftest", "checklist-dev-features"})
    for gate, (extras, areas) in WEB_GATE_STORE_AREAS.items():
        gate_packages[gate].update(_expand_tokens(extras, groups))
        gate_packages[gate].update(f"{STORE_PREFIX}{area}" for area in areas)
