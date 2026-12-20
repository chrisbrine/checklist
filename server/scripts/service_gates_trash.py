"""Shared temporary fixture directory helper for server/scripts tests.

Run the server/scripts suite under /shared/bin/fleet-task, for example
`/shared/bin/fleet-task -- python3 -B -m unittest discover -s scripts -p 'test_*.py'`
from server/. Fixtures are created under tempfile.gettempdir() (TMPDIR) and are
never deleted or copied:

- Under fleet-task, TMPDIR is a private `.fleet-task-v2-*` folder beside the
  managed Trash. Fixtures stay there, and fleet-task retires the whole scratch
  folder into that Trash when the job exits.
- Outside fleet-task, a finished fixture is renamed into a Trash on the same
  mount: /workspaces/.trash when present, else ~/.Trash on macOS. The rename
  never replaces an existing Trash entry: it uses renameat2(RENAME_NOREPLACE) on
  Linux or renamex_np(RENAME_EXCL) on macOS, and when the name is taken (or the
  file system has no no-replace rename) it moves the fixture into a new unique
  folder `<name>-<random>/` that mkdtemp created exclusively. A collision
  therefore leaves both the existing entry and the fixture intact.
- Outside fleet-task, when TMPDIR (usually /tmp) and the Trash are on different
  mounts, as in the agent containers, or no Trash exists on this platform, the
  fixture stays in TMPDIR: it is never deleted or copied across mounts, so such
  runs accumulate folders in /tmp. Use fleet-task to avoid that.
"""

import ctypes
import errno
import os
from pathlib import Path
import sys
import tempfile

WORKSPACE_TRASH = Path("/workspaces/.trash")
AT_FDCWD = -100
LINUX_RENAME_NOREPLACE = 1
DARWIN_RENAME_EXCL = 0x4
# Errors that mean "this kernel or file system has no no-replace rename".
NOREPLACE_UNSUPPORTED = frozenset({errno.ENOSYS, errno.EINVAL, errno.ENOTSUP, errno.EOPNOTSUPP})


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


def _native_noreplace(platform: str):
    """Return a libc call (source, destination) -> int that never replaces, or None."""
    try:
        libc = ctypes.CDLL(None, use_errno=True)
    except OSError:
        return None
    if platform.startswith("linux"):
        renameat2 = getattr(libc, "renameat2", None)
        if renameat2 is None:
            return None
        renameat2.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
        renameat2.restype = ctypes.c_int
        return lambda src, dst: renameat2(AT_FDCWD, src, AT_FDCWD, dst, LINUX_RENAME_NOREPLACE)
    if platform == "darwin":
        renamex_np = getattr(libc, "renamex_np", None)
        if renamex_np is None:
            return None
        renamex_np.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
        renamex_np.restype = ctypes.c_int
        return lambda src, dst: renamex_np(src, dst, DARWIN_RENAME_EXCL)
    return None


def _rename_noreplace(source: Path, destination: Path, platform: str = sys.platform) -> bool:
    """Atomically rename unless destination exists.

    Return True when renamed, False when no no-replace rename is available here,
    and raise OSError (FileExistsError, EXDEV, ...) when the kernel refuses.
    """
    call = _native_noreplace(platform)
    if call is None:
        return False
    if call(os.fsencode(source), os.fsencode(destination)) == 0:
        return True
    code = ctypes.get_errno()
    if code in NOREPLACE_UNSUPPORTED:
        return False
    raise OSError(code, os.strerror(code), str(source), None, str(destination))


def _rename_into_unique_folder(fixture: Path, trash: Path) -> Path:
    """Move fixture into a new folder that mkdtemp created exclusively in trash.

    If that rename still fails (for example EXDEV across bind mounts on one
    device), the new folder stays empty in the Trash and the fixture stays put.
    """
    holder = Path(tempfile.mkdtemp(dir=trash, prefix=f"{fixture.name}-"))
    destination = holder / fixture.name
    os.rename(fixture, destination)
    return destination


def _move_into_trash(fixture: Path, trash: Path) -> Path:
    if fixture.lstat().st_dev != trash.stat().st_dev:
        raise OSError(errno.EXDEV, os.strerror(errno.EXDEV), str(fixture), None, str(trash))
    destination = trash / fixture.name
    try:
        if _rename_noreplace(fixture, destination):
            return destination
    except FileExistsError:
        pass
    return _rename_into_unique_folder(fixture, trash)


def retire_sync_fixture(
    fixture: Path,
    *,
    workspace_trash: Path = WORKSPACE_TRASH,
    home: Path | None = None,
    platform: str = sys.platform,
) -> Path | None:
    """Retire a test fixture without deleting; return destination or None if left in place.

    Under fleet-task the fixture stays in its TMPDIR scratch (fleet-task retires
    it). Otherwise it moves into a same-mount Trash without ever replacing an
    existing entry (a taken name gets a new unique folder). Across mounts, or
    with no Trash, it stays in TMPDIR and is never deleted or copied; see the
    module docstring. `platform` selects the Trash only; the no-replace rename
    always uses the running system's libc.
    """
    if not fixture.exists() and not fixture.is_symlink():
        return None
    if _under_fleet_task(fixture):
        return None
    trash = _same_mount_trash(workspace_trash=workspace_trash, home=home, platform=platform)
    if trash is None or fixture.parent == trash:
        return None
    try:
        return _move_into_trash(fixture, trash)
    except OSError as error:
        if error.errno == errno.EXDEV:
            return None
        raise


def make_fixture_dir(case, prefix: str) -> Path:
    """Create a fixture directory under tempfile.gettempdir() and register non-deleting retirement."""
    fixture = Path(tempfile.mkdtemp(prefix=prefix)).resolve()
    case.addCleanup(retire_sync_fixture, fixture)
    return fixture
