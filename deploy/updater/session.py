"""Hold the host's shared session lease across a complete stdio/relay invocation."""
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from storage import Busy, lease


def launch(root, program, args):
    if program not in ("checklist", "checklist-relay"):
        raise ValueError("expected a Checklist program")
    if sys.platform == "win32":
        program += ".exe"
    with lease(root / ".sessions.lock", shared=True):
        folder = root / "current" if sys.platform == "linux" else root
        return subprocess.call([folder / program, *args])


if __name__ == "__main__":
    try:
        sys.exit(launch(Path(sys.argv[1]), sys.argv[2], sys.argv[3:]))
    except Busy:
        sys.exit(75)
