"""Generate synthetic bundle catalogs for corruption and production-cardinality tests."""

from hashlib import sha256
from pathlib import Path
import shutil
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "src/move_verify"))
from evidence import Directory, canonical, decode, sha
from inventory_streams import FILES, MANAGED, SEAL_FIELDS, admit_catalogs
from record_contract import FAMILIES
from source_frames import check_sealed_streams, read_export_manifest


def write_stream(root, path, rows):
    digest, size, count = sha256(), 0, 0
    with (root / path).open("wb") as out:
        for row in rows:
            frame = canonical(row) + b"\n"
            out.write(frame)
            digest.update(frame)
            size += len(frame)
            count += 1
    return {"path": path, "bytes": str(size), "record_count": count, "sha256": digest.hexdigest()}


def families():
    pairs = [(table, label) for table, label in [("events", "events"), ("sqlite_sequence", "events"),
                                                 ("cursors", "excluded")]]
    pairs.extend(("records", name) for name in sorted(FAMILIES))
    return [{"table": table, "label": label, "counts": {}, "sha256": sha(b""), "path": None}
            for table, label in pairs]


def file_rows(root, blobs):
    (root / "managed").mkdir()
    for index in range(blobs):
        payload = index.to_bytes(4, "big")
        (root / "managed" / sha(payload)).write_bytes(payload)
    for path in sorted((root / "managed").iterdir()):
        yield {"bytes": "4", "path": f"managed/{path.name}", "record_count": 0, "sha256": path.name}


def source(family, reference, representation):
    return {"family": family, "source_ref": reference, "representation": representation,
            "project_id": None, "ticket_id": None}


def inventory_rows(paths, authorities, unavailable, blobs):
    for index in range(unavailable):
        yield {"source": source("manifest", f"missing-{index:08d}", ""), "state": "excluded",
               "reason": "outside_store_root"}
    for index in range(2):
        yield {"source": source("source_execution", f"external-{index:08d}", ""), "state": "external_reference"}
    for index in range(authorities):
        digest = sha(((index % paths) % blobs).to_bytes(4, "big"))
        yield {"source": source("storage_job", f"synthetic-{index:08d}", "stage:preview"), "state": "captured",
               "source_locator": f"objects/synthetic-{index % paths:08d}", "kind": "file",
               "executable": False, "locator": f"managed/{digest}", "bytes": "4", "sha256": digest}


def write_manifest(root, manifest):
    manifest["source_snapshot_id"] = sha(canonical({key: manifest[key] for key in SEAL_FIELDS}))
    raw = canonical(manifest) + b"\n"
    (root / "manifest.json").write_bytes(raw)
    return sha(raw)


def build(root, paths=2, authorities=3, unavailable=2, blobs=2):
    (root / "inventory").mkdir(parents=True)
    manifest = {
        "format": "checklist-move", "version": 2, "schema_version": 6,
        "captured_at": "2026-01-01T00:00:00Z", "exporter_build": "synthetic",
        "source_fingerprint": "a" * 64, "source_fence_id": "11111111-1111-4111-8111-111111111111",
        "source_incarnation": "22222222-2222-4222-8222-222222222222",
        "event_head": "0", "sqlite_event_high_water": "0", "families": families(),
        "files": write_stream(root, FILES, file_rows(root, blobs)),
        "managed_inventory": write_stream(root, MANAGED, inventory_rows(paths, authorities, unavailable, blobs)),
    }
    return write_manifest(root, manifest)


def admit(root):
    with Directory(root) as directory:
        manifest, digest = read_export_manifest(directory)
        metrics = admit_catalogs(directory, manifest)
        check_sealed_streams(directory, manifest)
    counts = {key: value for key, value in metrics["managed_states"].items() if value}
    return {"manifest": digest, "counts": {"files": metrics["files"]} | counts}


CASES = [
    ("files", FILES, b'"bytes":"4"'),
    ("managed_inventory", MANAGED, b'"source_locator":"objects/synthetic-00000000"'),
    ("managed_inventory", MANAGED, b'"reason":"outside_store_root"'),
    ("managed_inventory", MANAGED, b'"source_ref":"external-00000001"'),
]
MUTATIONS = ("changed", "dropped", "duplicated", "count", "resealed-duplicate")


def mutate(root, case, mutation):
    field, path, needle = CASES[case]
    stream = root / path
    rows = stream.read_bytes().splitlines(keepends=True)
    index = next(index for index, row in enumerate(rows) if needle in row)
    if mutation == "changed":
        offset = rows[index].index(needle) + len(needle) - 2
        rows[index] = rows[index][:offset] + b"9" + rows[index][offset + 1:]
    elif mutation == "dropped":
        rows.pop(index)
    elif mutation == "duplicated":
        rows.insert(index, rows[index])
    elif mutation == "resealed-duplicate":
        rows.insert(index, rows[index])
        manifest = decode((root / "manifest.json").read_bytes())
        combined = b"".join(rows)
        manifest[field].update(record_count=len(rows), bytes=str(len(combined)), sha256=sha(combined))
        write_manifest(root, manifest)
    elif mutation == "count":
        manifest = decode((root / "manifest.json").read_bytes())
        manifest[field]["record_count"] += 1
        write_manifest(root, manifest)
    else:
        raise ValueError("unknown inventory mutation")
    stream.write_bytes(b"".join(rows))


def build_cases(root):
    build(root / "valid")
    for case in range(len(CASES)):
        for mutation in MUTATIONS:
            target = root / f"{case}-{mutation}"
            shutil.copytree(root / "valid", target)
            mutate(target, case, mutation)


if __name__ == "__main__":
    action, path = sys.argv[1:]
    root = Path(path)
    if action == "benchmark":
        print(build(root, 119_487, 296_284, 1_089_461, 4_658))
    elif action == "cases":
        build_cases(root)
    elif action == "admit":
        print(admit(root))
    else:
        raise SystemExit("unknown fixture action")
