"""Shared temporary fixture directory helper for server/scripts tests.

Creates fixtures under tempfile.gettempdir() and retires them without deleting:
- Under /shared/bin/fleet-task, leaves fixtures in TMPDIR so fleet-task retires
  the whole scratch folder into its managed .trash on exit.
- Outside fleet-task, renames into a Trash on the same mount: /workspaces/.trash
  when present, else ~/.Trash on macOS. If the Trash is on another mount (EXDEV)
  or unavailable on this platform, leaves the fixture in TMPDIR rather than
  deleting or copying across mounts.
"""

import errno
from pathlib import Path
import sys
import tempfile

WORKSPACE_TRASH = Path("/workspaces/.trash")


def _under_fleet_task(path: Path) -> bool:
    parent = path.parent
    if not parent.name.startswith(".fleet-task-"):
        return False
    trash = parent.parent / ".trash"
    return trash.is_dir() and not trash.is_symlink()


def _same_mount_trash(
    *,
    workspace_trash: Path = WORKSPACE_TRASH,
    home: Path | None = None,
    platform: str = sys.platform,
) -> Path | None:
    if workspace_trash.is_dir() and not workspace_trash.is_symlink():
        return workspace_trash
    if platform == "darwin":
        trash = (home or Path.home()) / ".Trash"
        if trash.is_symlink():
            return None
        trash.mkdir(exist_ok=True)
        return trash
    return None


def retire_sync_fixture(
    fixture: Path,
    *,
    workspace_trash: Path = WORKSPACE_TRASH,
    home: Path | None = None,
    platform: str = sys.platform,
) -> Path | None:
    """Retire a test fixture without deleting; return destination or None if left in place."""
    if not fixture.exists() and not fixture.is_symlink():
        return None
    if _under_fleet_task(fixture):
        return None
    trash = _same_mount_trash(workspace_trash=workspace_trash, home=home, platform=platform)
    if trash is None or fixture.parent == trash:
        return None
    destination = trash / fixture.name
    try:
        fixture.rename(destination)
    except OSError as error:
        if error.errno == errno.EXDEV:
            return None
        raise
    return destination


def make_fixture_dir(case, prefix: str) -> Path:
    """Create a fixture directory under tempfile.gettempdir() and register non-deleting retirement."""
    fixture = Path(tempfile.mkdtemp(prefix=prefix)).resolve()
    case.addCleanup(retire_sync_fixture, fixture)
    return fixture
