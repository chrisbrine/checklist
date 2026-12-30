"""Local operator client only. Both commands must be launched under session.py."""
import json
import sys
from pathlib import Path


def gate(schema, action, candidate, previous, manifest):
    if action == "schema":
        # A protected file maintained by the server operator, never the offered manifest.
        print(Path(schema).read_text(encoding="ascii").strip())
    elif action == "preflight":
        if not all(Path(path).is_dir() for path in (candidate, previous)) or not Path(manifest).is_file():
            raise ValueError("expected a staged release")
    elif action == "resume":
        pending = json.loads((Path(previous) / ".channel.json").read_bytes())["pending"]
        if pending["phase"] != "resume_pending" or pending["candidate"] != candidate:
            raise ValueError("no durable release decision")
    elif action not in ("fence", "rollback", "health", "restored"):
        raise ValueError("unsupported operator action")
    # No resident broker on Windows. The updater holds the exclusive launcher
    # lease and checks process presence, sharing violations and both binaries.


if __name__ == "__main__":
    gate(*sys.argv[1:])
