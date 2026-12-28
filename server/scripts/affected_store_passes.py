"""Difftest targets of passes 39, 40 and 43, for STORE_GATE_SPECS in affected_store.py (CL-885).

Each row has the crates that the target's own files use. Crates below them follow by their Cargo edges.
"""

LIVE = ("activity-service",)

# target: (base_group, extra_non_store_keys_or_crates, store_area_suffixes)
PASS_GATE_SPECS = {
    "pass39_cl719": ("registry", ("checklist-client", "checklist-client-transport"), (*LIVE, "agent-service", "owner-service", "project-access", "projects")),
    "pass39_cl720": ("registry", ("checklist-client",), (*LIVE, "activity", "agent-service", "owner-service", "project-access", "project-service", "projects", "triage")),
    "pass39_cl722": ("registry", ("checklist-client",), LIVE),
    "pass39_cl723": ("registry", ("checklist-client", "checklist-client-transport"), (*LIVE, "records-service")),
    "pass39_cl724": ("registry", ("checklist-client-transport",), (*LIVE, "communication-service")),
    "pass39_cl725": ("registry", ("checklist-client",), LIVE),
    "pass39_cl726": ("registry", ("checklist-client",), LIVE),
    "pass40_cl729": ("registry", ("checklist-client-transport",), ("media-authoring", "media-decisions", "media-intake", "media-service")),
    "pass40_cl730": ("registry", ("checklist-client",), (*LIVE, "projects")),
    "pass40_cl731": ("registry", ("checklist-client", "checklist-client-transport", "object_operations", "edge"), (*LIVE, "media-service", "projects")),
    "pass40_cl806": ("registry", ("checklist-client", "object_operations", "edge"), (*LIVE, "agent-service", "media-service", "owner-service", "project-access", "records-service")),
    "pass40_cl821": ("registry", ("checklist-client",), LIVE),
    "pass40_cl834": ("registry", (), (*LIVE, "activity", "agent-service", "operations", "production-service", "project-service", "projects")),
    "pass40_cl839": ("registry", ("checklist-client", "object_operations", "edge"), (*LIVE, "media-service", "native")),
    "pass40_cl845": ("registry", ("object_operations", "object_recovery"), (*LIVE, "agent-service", "media-decisions", "records-service", "retention")),
    "pass40_cl869": ("registry", (), (*LIVE, "production-service", "retention")),
    "pass43_cl888": ("registry", (), (*LIVE, "production-service", "records-service", "retention")),
}
