"""Generate store SQL consumers of the verifier's derived read-model registry."""

from pathlib import Path
import json
import re
import sys

from derived import DERIVED_READS, VIEW_READS
from evidence import require


EXTRA_MODELS = {"agents_received_rows", "agents_scope_revision", "epic_incoming_refs",
                "epic_unproven_sources", "ticket_search_grams"}


def inventory(root, definitions):
    tables = {entry.removeprefix("table:") for entry in definitions if entry.startswith("table:")}
    views = {entry.removeprefix("view:") for entry in definitions if entry.startswith("view:")}
    expected = DERIVED_READS.keys() | EXTRA_MODELS
    require(expected <= tables and views == VIEW_READS.keys(), "derived reader registry differs from destination schema")
    readers = {name: [] for name in sorted(expected | views)}
    relations = "|".join(map(re.escape, readers))
    sql = re.compile(r"\b(?:FROM|JOIN|USING)\s+(?:ONLY\s+)?(?:checklist\.)?(" + relations + r")\b", re.I)
    for crate in sorted(root.glob("checklist-store-*")):
        for path in sorted((crate / "src").rglob("*")):
            if path.suffix not in {".sql", ".rs"} or "tests" in path.parts:
                continue
            hits = {name.lower() for name in sql.findall(path.read_text())}
            for name in sorted(hits):
                readers[name].append(str(path.relative_to(root)))
    return readers


if __name__ == "__main__":
    root = Path(__file__).resolve().parents[3]
    definitions = json.loads((root / "checklist-difftest/src/move_verify/schema_definitions.json").read_bytes())
    json.dump(inventory(root, definitions), sys.stdout, indent=2)
    print()
