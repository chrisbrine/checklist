"""Route changed SwiftPM inputs to their owning and dependent test targets."""

from pathlib import PurePosixPath

SHARED_CASES = {
    PurePosixPath("Tests/Shared/request-cases.json"): (
        "ChecklistNeedsYouTests", "ChecklistNeedsYouPlaceTests", "ChecklistFileReferencesTests"),
    PurePosixPath("Tests/Shared/live-classes.json"): ("ChecklistNeedsYouPlaceTests",),
    PurePosixPath("Tests/Shared/links.json"): ("ChecklistSharedTicketsTests",),
    PurePosixPath("Tests/Shared/next-step.json"): ("ChecklistSharedTicketsTests",),
    PurePosixPath("Tests/Shared/change-families.json"): ("ChecklistSharedTicketsTests",),
    PurePosixPath("Tests/Shared/ticket-bridge-parity.json"): ("ChecklistSharedTicketsTests",),
    PurePosixPath("Tests/Shared/workspace-people-cases.json"): (
        "ChecklistWorkspacePeopleTests", "ChecklistWorkspacePagesTests"),
    PurePosixPath("Tests/Shared/workspace-summary-cases.json"): (
        "ChecklistWorkspaceSummaryTests", "ChecklistWorkspacePagesTests"),
    PurePosixPath("Tests/Shared/workspace-admin-cases.json"): ("ChecklistWorkspaceAdminHostTests",),
    PurePosixPath("Tests/Shared/page-names.json"): ("ChecklistWorkspacePagesTests",),
    PurePosixPath("Tests/Shared/page-answers.json"): ("ChecklistWorkspacePagesTests",),
}


def owns(target, path):
    kind = target["type"]
    default = "Tests" if kind == "test" else "Sources"
    root = PurePosixPath(target.get("path") or f'{default}/{target["name"]}')
    if not path.is_relative_to(root):
        return False
    relative = path.relative_to(root)
    if any(relative.is_relative_to(item) for item in target.get("exclude", ())):
        return False
    sources = target.get("sources")
    return sources is None or any(relative.is_relative_to(item) for item in sources)


def dependencies(target):
    names = set()
    for dependency in target["dependencies"]:
        for key in ("byName", "target"):
            if key in dependency:
                names.add(dependency[key][0])
    return names


def changed_owners(targets, changed):
    owners = set()
    for filename in changed:
        path = PurePosixPath(filename)
        # Shared read contracts are loaded from disk, outside the Swift source roots.
        if path in SHARED_CASES:
            owners.update(SHARED_CASES[path])
            continue
        matches = {target["name"] for target in targets if owns(target, path)}
        if not matches:
            return None
        owners.update(matches)
    return owners


def add_dependents(targets, affected):
    dependents = {target["name"]: dependencies(target) for target in targets}
    while True:
        additions = {name for name, inputs in dependents.items() if inputs & affected} - affected
        if not additions:
            return
        affected.update(additions)


def affected_tests(manifest, changed):
    targets = manifest["targets"]
    affected = changed_owners(targets, changed)
    if affected is None:
        return None
    add_dependents(targets, affected)
    return sorted(target["name"] for target in targets
                  if target["type"] == "test" and target["name"] in affected)
