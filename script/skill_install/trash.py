"""Retire replaced or unused skill copies to the Trash; never delete (CL-423/CL-330).

Containers use the shared `/workspaces/.trash/` and macOS uses `~/.Trash`, falling back to
`/usr/bin/trash`. `CHECKLIST_TRASH_DIR` names another Trash folder (tests use it).
"""
import datetime
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import uuid

from .common import SkillError

CONTAINER_TRASH = Path('/workspaces/.trash')
TRASH_TOOL = Path('/usr/bin/trash')


def trash_root(platform, home):
    """`~/.Trash` on macOS, the container Trash elsewhere; refuse when neither route exists."""
    if platform == 'darwin':
        return home / '.Trash'
    if CONTAINER_TRASH.is_dir():
        return CONTAINER_TRASH
    raise SkillError(f'no Trash route on this host: {CONTAINER_TRASH} is not a folder')


def make_user_writable(root):
    for directory, folders, names in os.walk(root):
        for path in [Path(directory), *(Path(directory) / name for name in names)]:
            if not path.is_symlink():
                os.chmod(path, os.lstat(path).st_mode | stat.S_IWUSR)


def make_read_only(root):
    write_bits = stat.S_IWUSR | stat.S_IWGRP | stat.S_IWOTH
    for directory, folders, names in os.walk(root, topdown=False):
        for path in [*(Path(directory) / name for name in names), Path(directory)]:
            if not path.is_symlink():
                os.chmod(path, os.lstat(path).st_mode & ~write_bits)


def native_trash(path):
    if TRASH_TOOL.exists():
        result = subprocess.run([str(TRASH_TOOL), '--stopOnError', '--verbose', str(path)],
                                text=True, capture_output=True, check=True, timeout=45)
        prefix = '# Moved "' + str(path) + '" to "'
        for line in result.stdout.splitlines():
            if line.startswith(prefix) and line.endswith('"'):
                return Path(line[len(prefix):-1])
        raise SkillError('the Trash move did not report a location: ' + result.stdout.strip())
    raise SkillError('no Trash route for ' + str(path))


def move_to_trash(path, host, home):
    """Move into the Trash folder with a unique name; never delete."""
    override = os.environ.get('CHECKLIST_TRASH_DIR')
    trash = Path(override) if override else trash_root(sys.platform, home)
    stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%SZ')
    destination = trash / f'{path.name}-skill-{host}-{stamp}-{uuid.uuid4().hex[:8]}'
    try:
        trash.mkdir(parents=True, exist_ok=True)
        # The container Trash is another mount than the home folder, so a rename can fail there.
        return Path(shutil.move(str(path), str(destination)))
    except OSError:
        if override or sys.platform != 'darwin':
            raise
        return native_trash(path)


def discard(incoming, host, home):
    """Move an unused new copy to the Trash; report, never raise."""
    try:
        if incoming.exists():
            make_user_writable(incoming)
            return str(move_to_trash(incoming, host, home))
    except (OSError, SkillError, subprocess.SubprocessError) as error:
        return 'kept at ' + str(incoming) + ': ' + str(error)
    return None
