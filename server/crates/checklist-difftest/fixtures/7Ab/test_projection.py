"""Check the 7Ab generator's sealed source evidence without service credentials."""

import hashlib
import json
from contextlib import closing
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import unittest


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()


def digest(data):
    return hashlib.sha256(data).hexdigest()


class ProjectionFixture(unittest.TestCase):
    def test_generated_stream_and_managed_inventories(self):
        paths = Path(__file__).resolve().parent
        cases = ("exportable", "exportable-tags", "exportable-received", "exportable-history",
                 "exportable-graph", "exportable-kept-pages", "storage-history", "object-references",
                 "settled-deletion", "settled-deletion-inline", "replay-cutover", "unknown-event-unredacted")
        with tempfile.TemporaryDirectory() as temp:
            for case in cases:
                with self.subTest(case=case):
                    root = Path(temp) / case
                    subprocess.run(["python3", "-B", str(paths / "make_projection.py"), str(root), case],
                                   check=True, timeout=25)
                    if case.startswith("exportable"):
                        self.check_capture(root)
                    else:
                        self.check_projection(root)

    def check_capture(self, root):
        capture = root / "capture"
        manifest_bytes = (capture / "manifest.json").read_bytes()
        manifest = json.loads(manifest_bytes)
        fence = json.loads((root / "fence.json").read_bytes())
        self.assertEqual(fence["source_manifest_sha256"], digest(manifest_bytes))
        database = capture / "database.sqlite"
        self.assertEqual(manifest["databaseSHA256"], digest(database.read_bytes()))
        self.assertEqual(manifest["databaseSize"], database.stat().st_size)
        with closing(sqlite3.connect(database.as_uri() + "?mode=ro&immutable=1", uri=True)) as source:
            source.create_collation("checklist_storage_v2", lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
            self.assertEqual(source.execute("PRAGMA integrity_check").fetchone(), ("ok",))
            self.assertEqual(source.execute(
                "SELECT json_extract(data,'$.body') FROM records WHERE id='fictional-message'"
            ).fetchone(), ("Synthetic historical note",))
            if root.name == "exportable-tags":
                self.assertEqual(source.execute(
                    "SELECT tag.rowid,replay.rowid FROM records tag CROSS JOIN commands replay WHERE tag.type='tag'"
                ).fetchone(), (4, 4))
            if root.name == "exportable-received":
                self.assertEqual(source.execute("SELECT count(*) FROM records WHERE type='delivery'").fetchone(), (1,))
            for table in ("metadata", "records", "commands", "events", "cursors"):
                self.assertEqual(manifest["tableRows"][table], source.execute(f"SELECT count(*) FROM {table}").fetchone()[0])
        for asset in manifest["objects"]:
            content = (capture / "managed" / asset["descriptor"]["relativePath"]).read_bytes()
            self.assertEqual((asset["size"], asset["sha256"]), (len(content), digest(content)))

    def check_projection(self, root):
        bundle = root / "bundle"
        manifest = json.loads((bundle / "manifest.json").read_bytes())
        seal_fields = ("families", "files", "managed_inventory", "source_fence_id", "source_fingerprint",
                       "source_incarnation")
        self.assertEqual(digest(canonical({key: manifest[key] for key in seal_fields})), manifest["source_snapshot_id"])
        fence = json.loads((root / "fence.json").read_bytes())
        self.assertEqual(fence["source_manifest_sha256"], digest((root / "capture/manifest.json").read_bytes()))
        for file in manifest["files"]:
            content = (bundle / file["path"]).read_bytes()
            self.assertEqual(file["sha256"], digest(content), file["path"])
            self.assertEqual(file["bytes"], str(len(content)), file["path"])
            if file["path"].startswith("records/"):
                self.assertEqual(file["record_count"], len(content.splitlines()), file["path"])
                family = next(item for item in manifest["families"] if item["path"] == file["path"])
                self.check_stream(family, content)

    def check_stream(self, family, content):
        ordered = {"project", "status", "tag", "group", "task", "message", "request", "delivery"}
        for line in content.splitlines():
            row = json.loads(line)
            self.assertEqual(line, canonical(row), family["path"])
            has_rowid = family["table"] == "commands" or (
                family["table"] == "records" and
                (family["label"] in ordered or (family["label"] == "storage_job" and
                 row["body"]["data"].get("cause") == "media_round_delete"))
            )
            self.assertEqual(row["source_ordinal"] is not None, has_rowid, family["path"])


if __name__ == "__main__":
    unittest.main()
