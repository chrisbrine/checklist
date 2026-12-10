"""Cargo build routing and compatibility routes for the retired store facade."""

STORE_FACADE = "checklist-store"
STORE_BUILD_AREAS = {"checklist-store-triage", "checklist-store-media-authoring"}
ROUTING_DEPENDENCIES = {
    "checklist-api": {STORE_FACADE},
    "checklist-api-registry": {STORE_FACADE},
    "checklist-server": {STORE_FACADE},
    STORE_FACADE: {"checklist-objects", "checklist-store-runtime"},
}


def direct_store_build(root, path, package, build_only):
    return (build_only and package in STORE_BUILD_AREAS
            and path.startswith(f"crates/{package}/src/") and (root / path).is_file())


def reverse_dependents(changed, dependencies):
    affected = set(changed)
    while True:
        new = {name for name, deps in dependencies.items() if deps & affected} - affected
        if not new:
            return affected
        affected.update(new)


def routing_dependents(changed, dependencies, direct=False):
    if direct:
        return reverse_dependents(changed, dependencies)
    store_areas = {name for name in dependencies if name.startswith(f"{STORE_FACADE}-")}
    origins = changed | ({STORE_FACADE} if changed & store_areas else set())
    routing = {
        name: dependencies.get(name, set()) | ROUTING_DEPENDENCIES.get(name, set())
        for name in dependencies.keys() | ROUTING_DEPENDENCIES.keys()
    }
    affected = reverse_dependents(origins, routing)
    if STORE_FACADE in affected and STORE_FACADE not in dependencies:
        affected.update(store_areas)
    return affected
