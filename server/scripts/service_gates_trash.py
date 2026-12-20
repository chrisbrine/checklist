from pathlib import Path
import errno
import shutil


def retire_sync_fixture(fixture):
    candidates = [Path.home() / ".Trash"]
    workspace_trash = Path("/workspaces/.trash")
    if workspace_trash.is_dir():
        candidates.append(workspace_trash)
    for trash in candidates:
        trash.mkdir(exist_ok=True)
        try:
            fixture.rename(trash / fixture.name)
            return
        except OSError as error:
            if error.errno != errno.EXDEV:
                raise
    trash = candidates[0]
    shutil.move(str(fixture), str(trash / fixture.name))
