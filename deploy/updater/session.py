"""Hold the host's shared session lease across a complete stdio/relay invocation."""
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from storage import Busy, lease, manifest, read_state


def launch(root, program, args):
    if program not in ("checklist", "checklist-relay"):
        raise ValueError("expected a Checklist program")
    if sys.platform == "win32":
        program += ".exe"
    with lease(root / ".sessions.lock", shared=True):
        # A crashed updater loses its handle but leaves the journal. Never
        # launch either fixed name until the entire transaction is finalized.
        target = {"linux": manifest.STATIC, "darwin": manifest.DARWIN, "win32": manifest.WINDOWS}
        try:
            state = read_state(root, target[sys.platform])
        except (ValueError, OSError, KeyError, TypeError) as error:
            raise Busy("unavailable installation state") from error
        if "pending" in state:
            raise Busy("update recovery pending")
        folder = root / "current" if sys.platform == "linux" else root
        return subprocess.call([folder / program, *args])


if __name__ == "__main__":
    try:
        sys.exit(launch(Path(sys.argv[1]), sys.argv[2], sys.argv[3:]))
    except Busy:
        sys.exit(75)
