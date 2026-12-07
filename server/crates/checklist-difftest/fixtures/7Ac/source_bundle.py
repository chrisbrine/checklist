"""Write a tiny sealed move bundle from a subset of the 7Aa synthetic fixture."""

from contextlib import closing
from pathlib import Path
import sqlite3
import subprocess

from bundle import stream_path
from inventory_streams import SEAL_FIELDS
from capture import collation, open_capture
from evidence import canonical, decode, sha
from record_contract import FAMILIES
from streams import project_source


def make(root):
    maker = Path(__file__).resolve().parents[1] / "7Aa" / "make_capture.py"
    subprocess.run(["python3", "-B", str(maker), str(root), "normal"], check=True, capture_output=True, timeout=30)
    capture, fence = root / "capture", root / "fence.json"
    manifest = revise_capture(capture)
    marker = decode(fence.read_bytes())
    marker["source_manifest_sha256"] = sha(canonical(manifest))
    fence.write_bytes(canonical(marker))
    approved = sha(canonical(marker))
    bundle = root / "bundle"
    bundle.mkdir()
    (bundle / "records").mkdir()
    with open_capture(capture, fence, approved) as source:
        exact = write_bundle(bundle, source)
    scratch = root / "work"
    scratch.mkdir(mode=0o700)
    return {"capture": str(capture), "fence": str(fence), "fence_sha256": approved,
            "bundle": str(bundle), "manifest_sha256": exact, "scratch": str(scratch)}


def revise_capture(capture):
    path = capture / "database.sqlite"
    with closing(sqlite3.connect(path)) as db:
        db.create_collation("checklist_storage_v2", collation)
        db.execute("DELETE FROM records WHERE type NOT IN ('task','project')")
        db.execute("DELETE FROM metadata WHERE key NOT IN ('store_identity','incarnation','cursor_seal_key')")
        db.execute("DELETE FROM commands")
        db.execute("DELETE FROM events")
        db.commit()
    manifest_path = capture / "manifest.json"
    manifest = decode(manifest_path.read_bytes())
    manifest.update(databaseSize=path.stat().st_size, databaseSHA256=sha(path.read_bytes()), objects=[],
                    unavailable=[], externalReferences=[], recordFamilies={"task": 1, "project": 1},
                    tableRows={"records": 2, "metadata": 3, "commands": 0, "events": 0, "cursors": 1})
    manifest_path.write_bytes(canonical(manifest))
    return manifest


def emit(root, table, label, rows, counts=None):
    data = b"".join(canonical(row) + b"\n" for row in rows)
    digest = sha(data)
    path = None
    file = None
    if rows:
        path = stream_path(table, label)
        (root / path).write_bytes(data)
        file = {"path": path, "bytes": str(len(data)), "sha256": digest, "record_count": len(rows)}
    counts = counts or ({"retained": len(rows)} if rows else {})
    return {"table": table, "label": label, "counts": counts, "path": path, "sha256": digest}, file


def entry(name, body, *, revision=None, order=None, epic=None, state="retained"):
    return {"key": [name], "body": body, "revision": revision, "source_ordinal": order,
            "source_epic_payload": epic, "disposition": state}


def streams(root, db):
    groups = {}
    for family, key, scope, revision, data, order in db.execute("SELECT type,id,project_id,revision,data,rowid FROM records"):
        groups[family] = [entry(key, {"project_id": scope, "data": decode(data)}, revision=revision,
                                order=str(order), epic="valid")]
    yield from (emit(root, "records", family, groups.get(family, [])) for family in sorted(FAMILIES))
    for key, raw in db.execute("SELECT key,value FROM metadata WHERE key!='cursor_seal_key' ORDER BY key"):
        original = raw if key == "incarnation" else decode(raw)
        value = project_source(original, "metadata")
        state = "retained" if value == original else "redacted"
        yield emit(root, "metadata", key, [entry(key, {"value": value}, state=state)], {state: 1})
    yield emit(root, "metadata", "cursor_seal_key", [entry("cursor_seal_key", {"value": None}, state="excluded")],
               {"excluded": 1})
    high_water, = db.execute("SELECT seq FROM sqlite_sequence WHERE name='events'").fetchone()
    yield emit(root, "sqlite_sequence", "events", [entry("events", {"seq": str(high_water)})])
    yield emit(root, "cursors", "excluded", [], {"excluded": 1})
    yield emit(root, "events", "events", [])


def write_bundle(root, capture):
    with capture.sqlite() as db:
        families, files = zip(*streams(root, db), strict=True)
        high_water, = db.execute("SELECT seq FROM sqlite_sequence WHERE name='events'").fetchone()
    manifest = {"families": list(families), "files": [part for part in files if part], "managed_inventory": [],
                "source_fence_id": capture.marker["fence_id"], "source_incarnation": capture.marker["source_incarnation"],
                "source_fingerprint": capture.fingerprint(), "format": "checklist-move", "version": 1,
                "exporter_build": "synthetic", "schema_version": 6, "event_head": "0",
                "sqlite_event_high_water": str(high_water), "captured_at": capture.marker["captured_at"]}
    manifest["source_snapshot_id"] = sha(canonical({key: manifest[key] for key in SEAL_FIELDS}))
    content = canonical(manifest) + b"\n"
    (root / "manifest.json").write_bytes(content)
    return sha(content)
