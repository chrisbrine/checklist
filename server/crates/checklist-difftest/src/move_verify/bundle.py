"""Independently bind the 7Aa manifest to the protected capture and its files."""

from dataclasses import dataclass
from pathlib import Path

from capture import descriptors, inventory_absences, uuid_text
from evidence import Directory, canonical, checksum, exact, require
from inventory_streams import check_manifest, files as file_rows, inventory_index, managed_rows
from move_limits import LIMITS
from record_contract import wire_integer
from streams import DISPOSITIONS, METADATA, TABLES, Streams


def stream_path(table, label):
    portable = b"abcdefghijklmnopqrstuvwxyz0123456789-_"
    name = "".join(chr(byte) if byte in portable else f"~{byte:02x}" for byte in label.encode("utf-8"))
    return f"records/{table}--{name}.ndjson"


def valid_stream_path(table, label, path):
    old = f"records/{table}--{label.rstrip(':')}.ndjson"
    return path in (stream_path(table, label), old)


def inventory_key(item):
    source = item["source"]
    key = source["family"], source["source_ref"], source["representation"]
    if key[0] == "storage_job" and key[2] == "pending_deletion" and item["state"] == "captured":
        return (*key, item["source_locator"])
    return key


@dataclass
class Bundle:
    root: Path
    capture: object
    manifest: dict
    manifest_sha: str
    files: dict

    @classmethod
    def load(cls, root, capture, approved, families):
        with Directory(root) as directory:
            manifest, manifest_digest = directory.json("manifest.json", LIMITS["manifest_bytes"])
            require(exact(manifest_digest, approved), "export manifest approved digest differs")
            check_manifest(manifest)
            files = unique_files(file_rows(directory, manifest))
        require(manifest["source_incarnation"] == uuid_text(capture.marker["source_incarnation"])
                and manifest["source_fence_id"] == uuid_text(capture.marker["fence_id"])
                and manifest["source_fingerprint"] == capture.fingerprint()
                and exact(manifest["schema_version"], capture.manifest["schema"])
                and manifest["captured_at"] == capture.marker["captured_at"],
                "export is from a different capture")
        result = cls(Path(root), capture, manifest, manifest_digest, files)
        result.check_families(families)
        result.check_inventory()
        return result

    def check_families(self, registered):
        pairs, claimed, records = set(), set(), set()
        for row in self.manifest["families"]:
            table, label, path = row["table"], row["label"], row["path"]
            pair = table, label
            require(pair not in pairs and table in TABLES and label, "invalid or duplicate family")
            pairs.add(pair)
            if table == "records":
                records.add(label)
            elif table == "metadata":
                require(label in METADATA, "unrecognized metadata family")
            elif table == "commands":
                require(label in DISPOSITIONS and label != "excluded", "unrecognized command family")
            else:
                require(pair in {("cursors", "excluded"), ("events", "events"), ("sqlite_sequence", "events")},
                        "unrecognized allocator, event or cursor family")
            require(all(key in DISPOSITIONS and type(n) is int and n > 0 for key, n in row["counts"].items()),
                    "unknown disposition or invalid row count")
            if path is not None:
                require(valid_stream_path(table, label, path) and path not in claimed,
                        "family path does not match label")
                file = self.files[path]
                require(exact(file["record_count"], sum(row["counts"].values())) and file["sha256"] == row["sha256"],
                        "family file inventory differs")
                claimed.add(path)
        require(records == registered and {("events", "events"), ("sqlite_sequence", "events"),
                                           ("cursors", "excluded")} <= pairs, "family inventory incomplete")
        require(claimed == {path for path in self.files if path.startswith("records/")}, "unclaimed row file")

    def check_inventory(self):
        with inventory_index(self.root) as index:
            seed_inventory(index, self.capture.manifest)
            managed_files = set()
            for item in managed_rows(self):
                self.check_inventory_row(index, item)
                if item["state"] == "captured":
                    managed_files.add(item["locator"])
            require(index.execute("SELECT NOT EXISTS(SELECT 1 FROM expected WHERE count > 0)").fetchone()[0],
                "capture inventory entries were omitted")
        require(managed_files == {path for path in self.files if path.startswith("managed/")}, "unclaimed managed file")

    def check_inventory_row(self, index, item):
        source = item["source"]
        authority = source["family"] + ":" + source["source_ref"]
        if source["representation"]:
            authority += ":" + source["representation"]
        key = canonical(inventory_key(item))
        require(index.execute("INSERT OR IGNORE INTO consumed VALUES (?)", (key,)).rowcount == 1,
                "duplicate export authority")
        if item["state"] == "captured":
            self.captured(item, index, authority)
        else:
            check_absence(item, index, authority)

    def captured(self, item, index, authority):
        fields = ("kind", "executable", "bytes", "sha256")
        claim = ("captured", item["source_locator"], authority, *(item[name] for name in fields))
        require(take_inventory(index, claim), "managed source inventory differs")
        locator = "managed/" + item["sha256"]
        file = self.files[locator]
        require(item["locator"] == locator and file["bytes"] == item["bytes"]
                and file["sha256"] == item["sha256"] and exact(file["record_count"], 0), "object file descriptor differs")

    def verify_rows(self, db, target=None, ledger=None):
        with Directory(self.root) as root:
            for path, file in self.files.items():
                if path.startswith("managed/"):
                    checksum(root, path, (wire_integer(file["bytes"]), file["sha256"]))
            streams = Streams(self, db, target, ledger)
            result = streams.verify(root)
            require(root.json("manifest.json", LIMITS["manifest_bytes"])[1] == self.manifest_sha, "export manifest changed")
            return result


def unique_files(files):
    result = {}
    for item in files:
        name = item["path"]
        require(name not in result and name.startswith(("records/", "managed/")) and wire_integer(item["bytes"]) >= 0,
                "duplicate or invalid sealed file")
        result[name] = item
    return result


def seed_inventory(index, capture):
    index.executescript("""
        CREATE TABLE paths (path TEXT PRIMARY KEY) WITHOUT ROWID;
        CREATE TABLE expected (key BLOB PRIMARY KEY, count INTEGER NOT NULL) WITHOUT ROWID;
        CREATE TABLE consumed (key BLOB PRIMARY KEY) WITHOUT ROWID;
    """)
    index.executemany(
        "INSERT INTO expected VALUES (?,1) ON CONFLICT(key) DO UPDATE SET count=count+1",
        ((canonical(key),) for key in capture_inventory(index, capture)),
    )


def capture_inventory(index, capture):
    for item in descriptors(capture):
        desc = item["descriptor"]
        path = desc["relativePath"]
        require(index.execute("INSERT OR IGNORE INTO paths VALUES (?)", (path,)).rowcount == 1,
                "duplicate capture path")
        proof = (desc["kind"], desc["executable"], str(item["size"]), item["sha256"])
        for authority in desc["authorities"]:
            yield "captured", path, authority, *proof
    for authority, reason in inventory_absences(capture):
        yield "unavailable", authority, reason
    for authority in capture["externalReferences"]:
        yield "external", authority


def take_inventory(index, claim):
    return index.execute("UPDATE expected SET count=count-1 WHERE key=? AND count>0",
                         (canonical(claim),)).rowcount == 1


def check_absence(item, index, authority):
    require(all(item.get(field) is None for field in ("locator", "bytes", "sha256", "source_locator",
                                                       "kind", "executable")),
            "absent managed object contains bytes")
    state = item["state"]
    if state == "external_reference":
        require(item.get("reason") is None and take_inventory(index, ("external", authority)),
                "unexpected external source reference")
    else:
        reason = item["reason"]
        require(state == ABSENCE_STATES.get(reason) and take_inventory(index, ("unavailable", authority, reason)),
                "unexpected managed loss")


ABSENCE_STATES = {
    **dict.fromkeys(("captured_deleted", "evidence_cleaned", "original_cleaned"), "cleaned"),
    **dict.fromkeys(("managed_file_loss", "original_missing", "unavailable", "damaged",
                     "original_cleanup_pending", "deletion_object_absent"), "settled_missing"),
    **dict.fromkeys(("outside_store_root", "output_not_recorded", "rebuildable_source_build_cache",
                     "uncommitted_media_capture_staging_excluded", "pending_not_materialized"), "excluded"),
}
