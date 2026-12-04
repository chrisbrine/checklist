"""Independently bind the 7Aa manifest to the protected capture and its files."""

from collections import Counter
from dataclasses import dataclass
from pathlib import Path

from capture import descriptors, inventory_absences, uuid_text
from evidence import Directory, canonical, checksum, exact, require, sha
from record_contract import wire_integer
from streams import DISPOSITIONS, METADATA, TABLES, Streams


SEAL_FIELDS = ("families", "files", "managed_inventory", "source_fence_id", "source_fingerprint", "source_incarnation")
MANIFEST_FIELDS = {*SEAL_FIELDS, "captured_at", "event_head", "exporter_build", "format", "schema_version",
                   "source_snapshot_id", "sqlite_event_high_water", "version"}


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
            manifest, manifest_digest = directory.json("manifest.json")
        require(exact(manifest_digest, approved) and set(manifest) == MANIFEST_FIELDS
                and manifest["format"] == "checklist-move" and exact(manifest["version"], 1),
                "export manifest format or approved digest differs")
        require(manifest["source_incarnation"] == uuid_text(capture.marker["source_incarnation"])
                and manifest["source_fence_id"] == uuid_text(capture.marker["fence_id"])
                and manifest["source_fingerprint"] == capture.fingerprint()
                and exact(manifest["schema_version"], capture.manifest["schema"])
                and manifest["captured_at"] == capture.marker["captured_at"],
                "export is from a different capture")
        require(sha(canonical({name: manifest[name] for name in SEAL_FIELDS})) == manifest["source_snapshot_id"],
                "export snapshot seal differs")
        files = unique_files(manifest["files"])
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
                require(path == f"records/{table}--{label.rstrip(':')}.ndjson" and path not in claimed,
                        "family path does not match label")
                file = self.files[path]
                require(exact(file["record_count"], sum(row["counts"].values())) and file["sha256"] == row["sha256"],
                        "family file inventory differs")
                claimed.add(path)
        require(records == registered and {("events", "events"), ("sqlite_sequence", "events"),
                                           ("cursors", "excluded")} <= pairs, "family inventory incomplete")
        require(claimed == {path for path in self.files if path.startswith("records/")}, "unclaimed row file")

    def check_inventory(self):
        capture = self.capture.manifest
        expected, scopes = {}, set()
        for item in descriptors(capture):
            desc = item["descriptor"]
            key = desc["relativePath"]
            require(key not in expected, "duplicate capture path")
            expected[key] = ((desc["kind"], desc["executable"], str(item["size"]), item["sha256"]),
                             Counter(desc["authorities"]))
        absent = inventory_absences(capture)
        external = Counter(capture["externalReferences"])
        managed_files = set()
        for item in self.manifest["managed_inventory"]:
            source = item["source"]
            authority = source["family"] + ":" + source["source_ref"]
            if source["representation"]:
                authority += ":" + source["representation"]
            key = inventory_key(item)
            require(key not in scopes, "duplicate export authority")
            scopes.add(key)
            if item["state"] == "captured":
                self.captured(item, expected, authority)
                managed_files.add(item["locator"])
            else:
                check_absence(item, absent, external, authority)
        require(not any(any(counters.values()) for _proof, counters in expected.values())
                and not +absent and not +external, "capture inventory entries were omitted")
        require(managed_files == {path for path in self.files if path.startswith("managed/")}, "unclaimed managed file")

    def captured(self, item, expected, authority):
        proof, authorities = expected[item["source_locator"]]
        fields = ("kind", "executable", "bytes", "sha256")
        require(exact(tuple(item[name] for name in fields), proof) and authorities[authority] > 0,
                "managed source inventory differs")
        authorities[authority] -= 1
        locator = "managed/" + item["sha256"]
        file = self.files[locator]
        require(item["locator"] == locator and file["bytes"] == item["bytes"]
                and file["sha256"] == item["sha256"] and exact(file["record_count"], 0), "object file descriptor differs")

    def verify_rows(self, db, target=None, ledger=None):
        with Directory(self.root) as root:
            for path, file in self.files.items():
                if path.startswith("managed/"):
                    checksum(root, path, (wire_integer(file["bytes"]), file["sha256"]))
            result = Streams(self, db, target, ledger).verify(root)
            require(root.json("manifest.json")[1] == self.manifest_sha, "export manifest changed")
            return result


def unique_files(files):
    result = {}
    for item in files:
        name = item["path"]
        require(name not in result and name.startswith(("records/", "managed/")) and wire_integer(item["bytes"]) >= 0,
                "duplicate or invalid sealed file")
        result[name] = item
    return result


def check_absence(item, absent, external, authority):
    require(all(item.get(field) is None for field in ("locator", "bytes", "sha256")),
            "absent managed object contains bytes")
    state = item["state"]
    if state == "external_reference":
        require(item.get("reason") is None and external[authority] > 0, "unexpected external source reference")
        external[authority] -= 1
    else:
        key = authority, item["reason"]
        require(state == ABSENCE_STATES.get(item["reason"]) and absent[key] > 0,
                "unexpected managed loss")
        absent[key] -= 1


ABSENCE_STATES = {
    **dict.fromkeys(("captured_deleted", "evidence_cleaned", "original_cleaned"), "cleaned"),
    **dict.fromkeys(("managed_file_loss", "original_missing", "unavailable", "damaged",
                     "original_cleanup_pending", "deletion_object_absent"), "settled_missing"),
    **dict.fromkeys(("outside_store_root", "output_not_recorded", "rebuildable_source_build_cache",
                     "uncommitted_media_capture_staging_excluded", "pending_not_materialized"), "excluded"),
}
