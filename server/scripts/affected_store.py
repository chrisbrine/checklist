"""Cargo reverse-dependency and store-area gate routing for affected.py."""

from pathlib import Path

from affected_store_passes import PASS_GATE_SPECS
from affected_store_surfaces import ROUTED_AREA_CRATES, STORE_GATE_UMBRELLAS, STORE_RUNTIME, SURFACE_GATES
from affected_web import WEB_GATE_STORE_AREAS

STORE_FACADE = "checklist-store"
STORE_PREFIX = f"{STORE_FACADE}-"
STORE_CORE = "checklist-store-core"
STORE_MIGRATIONS = "checklist-store-migrations"
STORE_FOUNDATION = frozenset({
    STORE_CORE, STORE_MIGRATIONS, STORE_RUNTIME,
    "checklist-store-admission", "checklist-store-events", "checklist-store-identity",
})
CATALOG_TRIGGER_PACKAGES = frozenset({STORE_RUNTIME, "checklist-api-registry", "checklist-server"})
FULL_CATALOG_GATES = frozenset({"catalog", "catalog_scoped"})

# (base_group, extra_non_store_keys_or_crates, store_area_suffixes)
STORE_GATE_SPECS = {
    "deployed_edge": (None, ("edge", "checklist-api", "checklist-server"), ()),
    "mac_supervisor": (None, (), ()),
    "store_admission": (None, (STORE_CORE, STORE_MIGRATIONS, STORE_RUNTIME, "checklist-quality-compiler"), (
        "admission", "events", "backup-records", "records-service",
        "production-service", "project-service", "owner-service", "communication-service",
        "integrations",
    )),
    "integrations_pg": (None, (
        STORE_CORE, STORE_MIGRATIONS, "checklist-quality-compiler",
        "checklist-integration-core", "checklist-integration-intake",
        "checklist-integration-activity", "checklist-integration-writeback",
        "checklist-integration-runner", "checklist-integration-bridge",
        "checklist-api-integrations",
    ), ("integrations",)),
    "identity": ("registry", ("object_operations",), (
        "project-transfer", "project-access", "backup-records", "records-service",
        "communication-service", "native", "native-service", "agent-service",
    )),
    "owner_slice": ("registry", ("difftest",), (
        "owner", "owner-service", "communication-service", "authority", "review",
        "review-mutations", "review-batches", "project-service", "project-access", "native",
    )),
    "catalog": ("asm_native", (), ()),
    "catalog_scoped": ("assembled", ("checklist-cli", "object_operations", "edge"), ()),
    "mcp_recovery_roles": ("registry", ("checklist-client", "checklist-client-transport", "object_operations", "edge"), (
        "tickets", "authority", "communication", "communication-service", "activity",
        "activity-service", "agent-service", "media-service", "native",
        "project-service", "project-access", "owner-service",
        "backup-records", "records-service",
    )),
    "pass31": ("registry", ("checklist-client",), ("projects", "tickets", "triage", "authority", "activity", "activity-service", "agent-service", "project-service", "owner-service", "communication-service")),
    "pass32_33": ("registry", ("checklist-client",), ("projects", "tickets", "triage", "routing", "communication", "communication-service", "activity", "activity-service", "agent-service", "native-service", "authority", "owner-service", "project-service", "review-mutations", "review-batches")),
    "pass34": ("registry", ("checklist-client", "object_operations", "edge"), ("projects", "tickets", "triage", "authority", "review", "review-mutations", "review-batches", "communication", "communication-service", "agent-service", "owner-service", "project-service", "project-access", "records-service", "retention", "retention-effects", "operations", "production-service", "media-intake", "media-service")),
    "pass35": ("assembled", ("checklist-api-base", "checklist-api-objects", "object_operations", "checklist-client-transport", "checklist-cli-container-relay", "edge"), ("admission", "authority", "communication-service", "identity-service", "identity-access", "media-intake", "media-service", "native", "owner", "production-service", "project-access", "retention", "retention-effects", "records-service", "review", "review-mutations", "review-batches", "tickets", "triage", "project-service", "activity-service")),
    "pass36_skill_catalog": ("registry", ("checklist-client", "checklist-client-transport", "object_operations", "edge"), ("agent-service", "authority", "backup-records", "communication-service", "media-intake", "media-service", "native", "owner", "project-service", "records-service", "retention", "retention-effects", "review", "review-mutations", "review-batches", "tickets", "triage")),
    "pass36_delivery_resume": ("assembled", ("checklist-client", "checklist-client-transport", "object_operations", "edge"), ("activity-service", "agent-service", "authority", "communication-service", "media-intake", "media-service", "native", "native-service", "owner", "project-service", "retention", "retention-effects", "review", "review-mutations", "review-batches", "tickets", "triage")),
    "pass36_triage_handoff": ("registry", ("checklist-client", "checklist-client-transport", "object_operations", "edge"), ("agent-service", "authority", "communication-service", "media-intake", "media-service", "native", "owner", "project-service", "retention", "retention-effects", "review", "review-mutations", "review-batches", "tickets", "triage")),
    "scenarios": ("assembled", ("checklist-cli", "object_operations", "edge"), (
        "tickets", "triage", "authority", "review", "review-mutations", "review-batches", "communication",
        "communication-service", "media-authoring", "media-decisions", "media-intake",
        "media-service", "backup-records", "records", "records-service", "retention",
        "production-service", "native-service", "project-access", "owner-service", "agent-service",
    )),
    "workflow_effort_compare": ("registry", ("checklist-client", "object_operations", "edge"), ("tickets", "triage", "authority", "review", "review-mutations", "review-batches", "communication", "communication-service", "activity", "agent-service", "project-service", "project-access", "owner-service", "media-service")),
    "parity_projects": ("asm_native", (), (
        "tickets", "project-service", "project-access", "owner", "owner-service",
        "agent-service", "production-service",
    )),
    "parity_workflow": ("asm_native", (), (
        "tickets", "triage", "authority", "review", "review-mutations", "review-batches",
        "communication", "communication-service", "activity-service", "project-access", "owner-service",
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
    "large_board": ("registry", ("checklist-server",), (
        "activity-service", "project-access", "events", "communication-service",
        "project-service", "owner-service", "agent-service", "communication", "tickets", "projects",
    )),
    "ticket_context_parity": ("registry", ("object_operations",), (
        "tickets", "project-service", "project-access", "owner-service", "agent-service",
        "review", "review-mutations", "review-batches", "communication", "communication-service", "activity",
    )),
    "triages": ("registry", ("checklist-client",), (
        "triage", "tickets", "project-service", "project-access", "owner-service", "agent-service",
        "operations", "projects", "activity", "backup-records", "records-service",
    )),
    "authority": ("registry", ("checklist-client",), (
        "authority", "tickets", "triage", "review", "review-mutations", "review-batches", "communication",
        "communication-service", "activity-service", "project-service", "project-access",
    )),
    "review": ("registry", (), (
        "review", "review-mutations", "review-batches", "authority", "triage", "tickets",
        "project-service", "project-access", "owner-service", "communication-service", "agent-service",
    )),
    "communication": ("registry", ("checklist-client",), (
        "communication", "communication-service", "project-service",
    )),
    "activity": ("registry", (), ("activity", "activity-service", "communication", "communication-service", "project-service")),
    "media_authoring": ("registry", ("object_operations", "checklist-client"), (
        "media-authoring", "media-decisions", "media-intake", "media-service",
        "project-access", "operations",
    )),
    "media_intake": ("registry", ("object_operations", "edge"), (
        "media-authoring", "media-intake", "media-inspection", "media-service",
    )),
    "media_decisions": ("api", (), (
        "media-authoring", "media-decisions", "media-intake", "media-service", "retention-effects",
    )),
    "media_decisions_terminal": ("registry", (), (
        "media-authoring", "media-decisions", "media-service", "production-service",
        "records-service", "admission", "project-access", "retention-effects",
    )),
    "backup_records": ("registry", ("checklist-server",), (
        "backup-records", "records", "records-service", "production-service", "communication-service",
    )),
    "retention_records": ("registry", (), (
        "retention", "retention-effects", "records-service", "production-service", "project-access",
    )),
    # CL-696/CL-698: the indexed storage-job match and worker reads.
    "retention_job_scope": ("registry", (), (
        "admission", "retention", "backup-records", "records-service", "activity", "communication",
    )),
    # CL-712/CL-714/CL-717: reference-layout oracle, routed job wakeups and workload budgets.
    "job_wakeups": (None, (STORE_CORE, STORE_MIGRATIONS, STORE_RUNTIME, "checklist-api-registry"), ("admission", "production-service", "records-service")),
    "reference_layout": ("registry", (), ("projects", "routing")),
    "workload_budgets": ("registry", ("object_operations", "object_recovery"), ("admission", "projects", "tickets", "project-service", "retention", "retention-effects", "backup-records", "records-service", "production-service", "authority", "communication-service", "native", "owner", "owner-service", "project-access", "review", "review-mutations", "review-batches")),
    "project_transfer": ("registry", ("object_operations",), (
        "project-transfer", "project-access", "records", "backup-records",
        "records-service", "production-service", "retention", "owner-service",
    )),
    "object_lifecycle": ("registry", ("checklist-api-objects", "object_operations", "edge"), ()),
    "upload_reconcile": ("registry", ("checklist-api-objects", "object_operations", "edge"), (
        "native", "admission", "projects", "events", "activity", "communication",
        "records-service", "retention-effects", "media-intake", "media-service",
    )),
    "object_retention": ("registry", (
        "checklist-api-backup", "object_operations", "object_recovery", "checklist-object-delta", "checklist-server"), (
        "backup-records", "records-service", "retention", "retention-effects", "production-service",
        "agent-service", "media-decisions",
    )),
    # CL-844: round_files.rs drives a whole media round, so this one also needs the media and project areas (CL-885).
    "backup_capture": ("registry", (
        "checklist-api-backup", "object_operations", "object_recovery", "checklist-object-delta", "checklist-server"), (
        "backup-records", "records-service", "retention", "retention-effects", "production-service",
        "media-authoring", "media-decisions", "media-intake", "media-service", "operations", "project-access", "project-transfer")),
    "incremental_backups": ("registry", ("checklist-api-backup", "object_operations", "object_recovery", "checklist-object-delta"), (
        "backup-records", "records-service", "retention", "retention-effects",
    )),
    "native_capture": ("asm_native", (), ("native", "native-service", "authority", "review-batches", "project-access", "owner-service")),
    "native_cli": ("asm_native", (), ("native", "native-service", "agent-service", "project-access", "owner-service")),
    "native_desktop": ("registry", ("checklist-cli", "native", "checklist-client", "checklist-server"), (
        "native", "native-service", "agent-service", "project-access", "activity-service",
    )),
    "native_handoff": ("registry", ("checklist-cli", "native", "checklist-client"), (
        "native", "native-service", "agent-service", "communication-service", "project-access",
        "activity-service",
    )),
    "native_t3": ("asm_native", (), ("native", "agent-service")),
    "native_container": ("registry", ("checklist-client", "object_operations"), (
        "native", "native-service", "agent-service", "activity-service", "review-batches",
        "communication-service", "owner-service", "project-access",
    )),
    # CL-1027: folder bindings of container conversations, with the harness of native_container.
    "container_folder": ("registry", ("checklist-client", "object_operations"), (
        "native", "native-service", "agent-service",
        "communication-service", "owner-service", "project-access",
    )),
    "owner_agents": ("registry", (), (
        "agent-service", "native", "native-service", "activity", "activity-service",
        "communication", "communication-service", "operations", "production-service", "project-access",
    )),
    "owner_inbox": ("registry", (), (
        "owner", "owner-service", "media-authoring", "media-service", "communication-service",
    )),
    # CL-1006: batched ticket/triage queries and keyset pagination.
    "cl1006_batch_and_keyset": ("registry", (), (
        "agent-service", "communication-service", "project-service", "review-mutations", "review-batches",
    )),
    # CL-638 / CL-729 / CL-1017: catalog discovery rules & compiled broker/index parity.
    "catalog_discovery": ("registry", ("checklist-client-transport",), (
        "media-authoring", "media-decisions", "media-intake", "media-service",
    )),
    # CL-638: the gate inventory reads the production source of every server crate
    # (tests/rule_gate_inventory/source.rs); register_store_gates adds every crate.
    "rule_gate_inventory": (None, ("checklist-domain", "checklist-wire"), ()),
    **PASS_GATE_SPECS,
}


def is_store_area(package):
    return bool(package) and (
        (package.startswith(STORE_PREFIX) and package not in STORE_GATE_UMBRELLAS)
        or package in ROUTED_AREA_CRATES
    )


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
        if (p / "Cargo.toml").is_file() and p.name not in {
            "checklist-difftest", "checklist-dev-features", "checklist-test-pg",
            "checklist-test-pg-macros", "checklist-difftest-support",
        })
    for gate, (extras, areas) in WEB_GATE_STORE_AREAS.items():
        gate_packages[gate].update(_expand_tokens(extras, groups))
        gate_packages[gate].update(f"{STORE_PREFIX}{area}" for area in areas)
    for crate, gates in SURFACE_GATES.items():
        for gate in gates:
            if gate in gate_packages:
                gate_packages[gate].add(crate)
