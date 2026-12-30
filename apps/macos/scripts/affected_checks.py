"""Classify inputs to the single desktop release and native bridge."""
from pathlib import PurePosixPath

ROOTS = ("apps/desktop", "apps/macos", "apps/web", "server")
EXACT = {"Resources/AppIcon.icns", "script/retire_old_bundles.py",
         "script/publication_lock.py", "scripts/release/test_vectors.json"}


def affected_tests(changed):
    """A changed release input always requires the complete desktop qualification."""
    for filename in changed:
        path = PurePosixPath(filename)
        if path.is_absolute() or ".." in path.parts:
            raise ValueError("expected a repository-relative path")
        if str(path) in EXACT or any(path.is_relative_to(root) for root in ROOTS):
            return ["desktop", "bridge", "packaging"]
    return []
