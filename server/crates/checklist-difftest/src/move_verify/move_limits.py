"""Read the same bounds as the Rust move codec and importer."""

from pathlib import Path


LIMIT_TABLE = Path(__file__).resolve().parents[3] / "checklist-move-json/src/limits.txt"
LIMITS = {name: int(value) for name, value in
          (line.split() for line in LIMIT_TABLE.read_text().splitlines())}
