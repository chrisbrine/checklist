"""Stream the bundle catalogs sealed by a version 2 manifest."""

from contextlib import closing, contextmanager
import hashlib
import os
import re
import sqlite3
import tempfile
from pathlib import Path

from evidence import Directory, canonical, record_line, require, sha
from move_limits import LIMITS
from record_contract import wire_integer


FILES = "inventory/files.ndjson"
MANAGED = "inventory/managed.ndjson"
MAX_FILES = 500_256
SEAL_FIELDS = ("families", "files", "managed_inventory", "source_fence_id", "source_fingerprint", "source_incarnation")
MANIFEST_FIELDS = {*SEAL_FIELDS, "captured_at", "event_head", "exporter_build", "format", "schema_version",
                   "source_snapshot_id", "sqlite_event_high_water", "version"}


def check_manifest(manifest):
    require(set(manifest) == MANIFEST_FIELDS and manifest["format"] == "checklist-move"
            and type(manifest["version"]) is int and manifest["version"] in (1, 2),
            "export manifest format differs")
    seal = {name: manifest[name] for name in SEAL_FIELDS}
    require(sha(canonical(seal)) == manifest["source_snapshot_id"], "export snapshot seal differs")


def counts(descriptor):
    require(set(descriptor) == {"path", "bytes", "record_count", "sha256"}
            and isinstance(descriptor["bytes"], str)
            and isinstance(descriptor["sha256"], str)
            and re.fullmatch("[0-9a-f]{64}", descriptor["sha256"])
            and type(descriptor["record_count"]) is int, "invalid sealed file descriptor")
    size, count = wire_integer(descriptor["bytes"]), descriptor["record_count"]
    require(size >= count >= 0, "invalid sealed file counts")
    return size, count


def stream(directory, descriptor, path):
    require(isinstance(descriptor, dict) and descriptor.get("path") == path, "inventory stream path differs")
    size, expected_rows = counts(descriptor)
    digest = hashlib.sha256()
    remaining, rows = size, 0
    with directory.regular(path) as source:
        require(os.fstat(source.fileno()).st_size == size, "inventory stream length differs")
        while raw := source.readline(LIMITS["sealed_line_bytes"] + 1):
            rows += 1
            remaining -= len(raw)
            require(len(raw) <= LIMITS["sealed_line_bytes"] and raw.endswith(b"\n")
                    and rows <= expected_rows and remaining >= 0, "inventory stream framing or count differs")
            digest.update(raw)
            yield record_line(raw)
    require(remaining == 0 and rows == expected_rows and digest.hexdigest() == descriptor["sha256"],
            "inventory stream seal differs")


def files(directory, manifest):
    inventory = manifest["files"]
    if manifest.get("version", 1) == 1:
        yield from inventory
        return
    require(isinstance(inventory, dict) and counts(inventory)[1] <= MAX_FILES, "too many bundle files")
    previous = ""
    for row in stream(directory, inventory, FILES):
        counts(row)
        path = row["path"]
        require(isinstance(path, str) and len(path.encode()) <= 263 and path > previous,
                "invalid or unordered file descriptor")
        previous = path
        yield row


def managed(directory, manifest):
    inventory = manifest["managed_inventory"]
    if manifest.get("version", 1) == 1:
        yield from inventory
        return
    previous = b""
    for row in stream(directory, inventory, MANAGED):
        source = row["source"]
        family, representation = source["family"], source["representation"]
        locator = row.get("source_locator") if (family, representation) == ("storage_job", "pending_deletion") else None
        key = canonical((family, source["source_ref"], representation, source["project_id"], source["ticket_id"], locator))
        require(key > previous, "duplicate or unordered managed reference")
        previous = key
        yield row


def managed_at(root, manifest):
    with Directory(root) as directory:
        yield from managed(directory, manifest)


def managed_rows(bundle):
    if bundle.manifest.get("version", 1) == 1:
        return iter(bundle.manifest["managed_inventory"])
    return managed_at(bundle.root, bundle.manifest)


def admit_catalogs(directory, manifest):
    check_manifest(manifest)
    file_count = total_bytes = stream_rows = largest_stream = 0
    for row in files(directory, manifest):
        size = wire_integer(row["bytes"])
        file_count += 1
        total_bytes += size
        if row["path"].startswith("records/"):
            stream_rows += row["record_count"]
            largest_stream = max(largest_stream, size)
    states = dict.fromkeys(("captured", "cleaned", "settled_missing", "excluded", "external_reference"), 0)
    for row in managed(directory, manifest):
        state = row["state"]
        require(state in states, "invalid managed inventory state")
        states[state] += 1
    return {"files": file_count, "bytes": str(total_bytes), "rows": stream_rows,
            "largest_stream": str(largest_stream), "managed_states": states}


@contextmanager
def inventory_index(root):
    with tempfile.TemporaryDirectory(prefix="move-catalog-", dir=Path(root).parent) as directory:
        with closing(sqlite3.connect(Path(directory) / "catalog.sqlite")) as index:
            index.execute("PRAGMA temp_store=FILE")
            yield index
