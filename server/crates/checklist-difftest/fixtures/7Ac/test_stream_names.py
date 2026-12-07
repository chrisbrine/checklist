"""Exercise sealed path admission and row reads independently of the exporter."""

from contextlib import closing
from pathlib import Path
import sqlite3
from types import SimpleNamespace
from tempfile import TemporaryDirectory
import unittest

from bundle import Bundle, stream_path, valid_stream_path
from evidence import Directory, Refusal, canonical
from streams import Streams
from source_bundle import emit, entry


class StreamNames(unittest.TestCase):
    def test_portable_encoding_keeps_case_escape_and_separator_bytes(self):
        labels = ("name", "Name", "name:", "name::", "name~3a", "na/me", "é", "e\u0301")
        paths = {stream_path("metadata", label) for label in labels}
        self.assertEqual(len({path.lower() for path in paths}), len(labels))
        self.assertIn("records/metadata--~4eame.ndjson", paths)
        self.assertIn("records/metadata--name~7e3a.ndjson", paths)
        self.assertIn("records/metadata--na~2fme.ndjson", paths)
        self.assertTrue(valid_stream_path("metadata", "backup-generation:",
                                          "records/metadata--backup-generation.ndjson"))

    def test_both_purge_epoch_families_read_and_cannot_share_or_swap_paths(self):
        label = "command-operation-purge-epoch"
        with TemporaryDirectory() as temp, closing(sqlite3.connect(":memory:")) as db:
            root = Path(temp).resolve()
            (root / "records").mkdir()
            db.execute("CREATE TABLE metadata (key TEXT PRIMARY KEY, value TEXT)")
            rows = [(label, "singleton"), (label + ":fixture", "scoped")]
            db.executemany("INSERT INTO metadata VALUES (?, ?)", rows)
            families, files, staged = [], {}, {}
            for family_label, (key, value) in zip((label, label + ":"), rows, strict=True):
                row = entry(key, {"value": value})
                family, file = emit(root, "metadata", family_label, [row])
                families.append(family)
                files[file["path"]] = file
                staged[file["path"]] = [[1, canonical(["metadata", [key]]).hex(), None, canonical(row).hex()]]
            for table, name in (("events", "events"), ("sqlite_sequence", "events"), ("cursors", "excluded")):
                families.append(emit(root, table, name, [])[0])
            bundle = Bundle(root, None, {"families": families, "source_incarnation": "fixture"}, "", files)
            bundle.check_families(set())
            streams = Streams(bundle, db, SimpleNamespace(staged=staged.__getitem__))
            with Directory(root) as directory:
                for family in families[:2]:
                    result = streams.family(directory, family, 0)
                    self.assertEqual(result["rows"], 1)
                    self.assertEqual(result["target_staged_sha256"], family["sha256"])
            families[1]["path"] = families[0]["path"]
            with self.assertRaisesRegex(Refusal, "family path does not match label"):
                bundle.check_families(set())
            families[0]["path"] = stream_path("metadata", label + ":")
            with self.assertRaisesRegex(Refusal, "family path does not match label"):
                bundle.check_families(set())


if __name__ == "__main__":
    unittest.main()
