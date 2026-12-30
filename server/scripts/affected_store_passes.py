"""Difftest targets of passes 39, 40 and 43, for STORE_GATE_SPECS in affected_store.py (CL-885 / CL-1017).

Each row has the crates that the target's own files use. Crates below them follow by their Cargo edges.
"""

# target: (base_group, extra_non_store_keys_or_crates, store_area_suffixes)
PASS_GATE_SPECS = {
    "pass39_startup_feeds": (
        "registry",
        ("checklist-client", "checklist-client-transport"),
        ("activity", "activity-service", "agent-service", "owner-service", "project-access", "project-service", "projects", "triage"),
    ),
    "pass39_reads_bounds": (
        "registry",
        ("checklist-client", "checklist-client-transport"),
        ("activity-service", "communication-service"),
    ),
    "pass39_related_impact": ("registry", ("checklist-client",), ()),
    "pass40_context_recovery": (
        "registry",
        ("checklist-client", "checklist-client-transport"),
        ("activity-service", "projects"),
    ),
    "pass43_cl888": (
        "registry",
        ("checklist-client",),
        ("activity", "agent-service", "operations", "production-service", "project-service", "projects", "records-service", "retention"),
    ),
}
