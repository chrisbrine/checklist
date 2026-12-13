#!/usr/bin/env python3
"""Validate the Rust wire samples emitted by the focused server tests."""

import json
from pathlib import Path
import sys

from jsonschema import Draft202012Validator, FormatChecker

ROOT = Path(__file__).resolve().parents[1]
SAMPLES = {
    ("batch-review-operation", None),
    ("work-authority-operation", None),
    ("checklist-orchestrator", "current"),
    ("checklist-orchestrator", "updated"),
}


def main(lines):
    pending = SAMPLES.copy()
    for line in lines:
        if not line.startswith("CHECKLIST_SCHEMA_SAMPLE "):
            continue
        sample = json.loads(line.split(" ", 1)[1])
        key = (sample["contract"], sample.get("section"))
        if key not in SAMPLES:
            raise ValueError(f"Unexpected wire sample {key!r}")
        name, section = key
        path = ROOT / "contracts" / f"{name}.schema.json"
        schema = json.loads(path.read_text())
        if section:
            schema = {"$defs": schema["$defs"], **schema["properties"][section]}
        Draft202012Validator(schema, format_checker=FormatChecker()).validate(sample["data"])
        pending.discard(key)
    if pending:
        raise ValueError(f"Missing wire samples: {sorted(pending)!r}")
    print(f"{len(SAMPLES)} Rust wire samples validated")


if __name__ == "__main__":
    main(sys.stdin)
