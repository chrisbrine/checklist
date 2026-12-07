"""The capture inventory cannot supply its own file associations."""

import sqlite3
from types import SimpleNamespace

from capture import read_managed
from evidence import Directory, Refusal, canonical, sha
from source_files import source_references
from test_verify import Fixture


DIGEST = sha(b"one")
PROJECT = "fictional-project"
TICKET = "fictional-ticket"
BASE = f"source-captures/{PROJECT}/tree/source"


class SourceFiles(Fixture):
    def setUp(self):
        super().setUp()
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.db.executescript("CREATE TABLE records(type,id,project_id,data); CREATE TABLE metadata(key,value);")
        self.bundle = SimpleNamespace(root=self.work / "bundle", manifest={"managed_inventory": []}, capture=SimpleNamespace(
            manifest={"format": 1, "objects": []}))
        self.inventory = self.bundle.manifest["managed_inventory"]
        self.descriptors = self.bundle.capture.manifest["objects"]

    def insert(self, family, ident, **data):
        if family == "metadata":
            self.db.execute("INSERT INTO metadata VALUES(?,?)", (ident, canonical(data)))
        else:
            self.db.execute("INSERT INTO records VALUES(?,?,?,?)",
                            (family, ident, PROJECT, canonical(data | {"task_id": TICKET})))

    def file(self, family, ident, representation, path, **facts):
        source = dict(family=family, source_ref=ident, representation=representation,
                      project_id=None if family == "metadata" else PROJECT,
                      ticket_id=None if family == "metadata" else TICKET)
        row = dict(source=source, state="captured", source_locator=path,
                   kind="file", executable=False, sha256=DIGEST, bytes="3") | facts
        self.inventory.append(row)
        desc = dict(relativePath=path, kind=row["kind"], executable=row["executable"], authorities=[ident])
        if row["kind"] == "symlink":
            desc["linkTarget"] = "sample"
        self.descriptors.append(dict(descriptor=desc, sha256=row["sha256"], size=int(row["bytes"])))
        return row

    def absence(self, family, ident, representation, reason):
        self.inventory.append(dict(source=dict(family=family, source_ref=ident, representation=representation,
                                               project_id=PROJECT, ticket_id=TICKET),
                                   state="settled_missing", reason=reason))

    def test_unicode_scope_still_checks_the_exact_managed_locator(self):
        row = {"task_id": "ticket\U00010000", "output_path": "source-executions/output", "output_sha256": DIGEST}
        self.db.execute("INSERT INTO records VALUES(?,?,?,?)",
                        ("source_execution", "exec", PROJECT, canonical(row)))
        entry = self.file("source_execution", "exec", "output", "source-executions/output")
        entry["source"]["ticket_id"] = row["task_id"]
        source_references(self.bundle, self.db)
        entry["source_locator"] = "source-executions/other"
        with self.assertRaisesRegex(Refusal, "SQLite path differs"):
            source_references(self.bundle, self.db)

    def test_loss_receipt_compares_the_exact_scope(self):
        path, task = "source-executions/output", "ticket\U00010000"
        data = {"task_id": task, "output_path": path, "output_sha256": DIGEST}
        self.db.execute("INSERT INTO records VALUES(?,?,?,?)",
                        ("source_execution", "exec", PROJECT, canonical(data)))
        self.absence("source_execution", "exec", "output", "managed_file_loss")
        self.inventory[0]["source"]["ticket_id"] = task
        fields = ["source_execution:exec:output", path, "file", DIGEST, "", "0", ""]
        key = "storage-managed-loss:" + sha("\0".join(fields).encode())
        receipt = dict(format=1, authority=fields[0], record_id="exec", relative_path=path,
                       project_id=PROJECT, task_id=task, kind="file", executable=False, expected_sha256=DIGEST)
        self.insert("metadata", key, **receipt)
        source_references(self.bundle, self.db)
        receipt["task_id"] = "ticket\ufffd"
        self.db.execute("UPDATE metadata SET value=? WHERE key=?", (canonical(receipt), key))
        with self.assertRaisesRegex(Refusal, "SQLite managed loss receipt differs"):
            source_references(self.bundle, self.db)

    def test_every_file_reference_rejects_omission_and_reassignment(self):
        self.insert("attachment", "image", mode="managed", availability="available", path="objects/original",
                    preview_path="objects/preview", sha256=DIGEST, size=3)
        self.file("attachment", "image", "original", "objects/original")
        self.file("attachment", "image", "preview", "objects/preview")
        self.insert("project", PROJECT, icon_path="icons/icon", icon_asset={"id": "icon", "sha256": DIGEST})
        self.file("project", PROJECT, "icon", "icons/icon")
        self.insert("source_execution", "exec", output_path="source-executions/output", output_sha256=DIGEST)
        self.file("source_execution", "exec", "output", "source-executions/output")
        self.add_capture_files()
        original = dict(representation="original", stage="staging/attachment-imports/staged",
                        final="objects/final", size=3, sha256=DIGEST)
        self.insert("storage_job", "import", kind="attachment_import", state="finalized", objects=[original])
        self.absence("storage_job", "import", "stage:original", "pending_not_materialized")
        self.file("storage_job", "import", "final:original", "objects/final")
        catalog = "backup-historical-catalog:record"
        self.insert("metadata", catalog, path="objects/backup-catalogs/catalog", size=3, sha256=DIGEST)
        self.file("metadata", catalog, "historical_catalog", "objects/backup-catalogs/catalog")
        self.check()
        for index, item in enumerate(self.inventory.copy()):
            with self.subTest(key=item["source"]):
                self.inventory.pop(index)
                with self.assertRaisesRegex(Refusal, "authority missing"):
                    self.check()
                self.inventory.insert(index, item)
                if item["state"] == "captured":
                    old_path = item["source_locator"]
                    item["source_locator"] = "objects/wrong-file"
                    with self.assertRaisesRegex(Refusal, "path differs"):
                        self.check()
                    item["source_locator"] = old_path

    def add_capture_files(self):
        capture = dict(id="tree", project_id=PROJECT, snapshot_path=BASE, files=[
            dict(path="sample", kind="file", sha256=DIGEST, size=3),
            dict(path="link", kind="symlink", sha256=sha(b"sample"), target="sample"),
            dict(path="deleted", kind="deleted"),
        ])
        self.insert("source_capture", "tree", **capture)
        self.insert("manifest", "nested", evidence={"source_capture": capture})
        for family, ident in (("source_capture", "tree"), ("manifest", "nested")):
            self.file(family, ident, "tree:sample", BASE + "/sample")
            self.file(family, ident, "tree:link", BASE + "/link", kind="symlink", sha256=sha(b"sample"), bytes="6")
            self.absence(family, ident, "tree:deleted", "captured_deleted")

    def test_absolute_preview_needs_exact_store_root(self):
        self.bundle.capture.manifest["sourceRoot"] = "/different/manifest/root"
        self.insert("attachment", "image", mode="managed", availability="original_cleaned",
                    preview_path="/fictional/store/objects/preview")
        self.absence("attachment", "image", "", "original_cleaned")
        self.file("attachment", "image", "preview", "objects/preview")
        source_references(self.bundle, self.db, {"root": "/fictional/store"})
        with self.assertRaisesRegex(Refusal, "path differs"):
            source_references(self.bundle, self.db, {"root": "/other/store"})

    def test_capture_source_root_cannot_waive_an_existing_preview(self):
        self.bundle.capture.manifest["sourceRoot"] = "/different/manifest/root"
        self.insert("attachment", "image", mode="managed", availability="original_cleaned",
                    preview_path=str(self.work / "objects/preview"))
        self.absence("attachment", "image", "", "original_cleaned")
        self.absence("attachment", "image", "preview", "outside_store_root")
        (self.work / "objects").mkdir()
        (self.work / "objects/preview").write_bytes(b"preview")
        with self.assertRaisesRegex(Refusal, "managed SQLite disposition differs"):
            source_references(self.bundle, self.db, {"root": str(self.work)})

    def test_source_dispositions_must_account_for_every_authority(self):
        self.insert("source_execution", "exec")
        self.absence("source_execution", "exec", "", "output_not_recorded")
        self.insert("storage_job", "media", kind="attachment_import", state="staging",
                    attachment_owner_id="owner", objects=[])
        self.absence("storage_job", "media", "", "uncommitted_media_capture_staging_excluded")
        cache = "source-build-cache/" + DIGEST
        self.insert("storage_job", "cleanup", kind="ticket_object_delete", objects=[
            dict(relative_path=cache, state="pending", representation="source_build_cache"),
            dict(relative_path="objects/deleted", state="retained", sha256=DIGEST, size=3)])
        self.absence("storage_job", "cleanup", cache, "rebuildable_source_build_cache")
        self.absence("storage_job", "cleanup", "objects/deleted", "deletion_object_absent")
        self.insert("attachment", "link", mode="external_reference")
        self.absence("attachment", "link", "", None)
        self.inventory[-1]["state"] = "external_reference"
        self.check()
        for index, item in enumerate(self.inventory.copy()):
            with self.subTest(key=item["source"]):
                self.inventory.pop(index)
                with self.assertRaisesRegex(Refusal, "authority missing"):
                    self.check()
                self.inventory.insert(index, item)

    def test_preview_loss_needs_a_matching_sqlite_receipt_and_absent_bytes(self):
        preview = "objects/preview"
        self.insert("attachment", "image", mode="managed", availability="original_cleaned", preview_path=preview,
                    storage_job_id="import")
        self.insert("storage_job", "import", kind="attachment_import", state="committed",
                    attachment_id="image", objects=[dict(representation="preview", final=preview, sha256=DIGEST, size=3)])
        self.absence("attachment", "image", "", "original_cleaned")
        self.absence("attachment", "image", "preview", "managed_file_loss")
        with self.assertRaisesRegex(Refusal, "SQLite managed loss receipt missing"):
            self.check()
        fields = ["attachment:image:preview", preview, "file", "", "", "0", ""]
        key = "storage-managed-loss:" + sha("\0".join(fields).encode())
        self.insert("metadata", key, format=1, authority=fields[0], record_id="image", relative_path=preview,
                    project_id=PROJECT, task_id=TICKET, kind="file", executable=False,
                    last_known_sha256=DIGEST, last_known_size=3)
        self.check()
        (self.work / "objects").mkdir()
        (self.work / preview).write_bytes(b"existing preview")
        with self.assertRaisesRegex(Refusal, "omission hides preserved bytes"):
            source_references(self.bundle, self.db, {"root": str(self.work)})

    def test_evidence_cleaned_legacy_absence_requires_all_legacy_conditions(self):
        preview = "objects/preview"
        self.insert("attachment", "image", mode="managed", availability="original_cleaned", preview_path=preview)
        self.absence("attachment", "image", "", "original_cleaned")
        self.absence("attachment", "image", "preview", "evidence_cleaned")
        base = {"relative_path": preview, "state": "already_missing", "kind": "file", "sha256": DIGEST, "size": 3}
        receipt = {"cause": "done_evidence", "kind": "ticket_object_delete", "objects": [base]}
        def write_receipt(value):
            self.db.execute("DELETE FROM records WHERE id='cleanup'")
            self.insert("storage_job", "cleanup", **value)

        write_receipt(receipt)
        self.check()
        self.bundle.capture.manifest["managedLossProtocol"] = 1
        with self.assertRaisesRegex(Refusal, "SQLite cleanup proof missing"):
            self.check()
        self.bundle.capture.manifest.pop("managedLossProtocol")
        for changed in ({"cleanup_absence_protocol": 1}, {"objects": [base | {"absence_without_unlink": True}]}):
            with self.subTest(changed=changed):
                write_receipt(receipt | changed)
                with self.assertRaisesRegex(Refusal, "SQLite cleanup proof missing"):
                    self.check()
        self.bundle.capture.manifest["managedLossProtocol"] = 1
        write_receipt(receipt | {"objects": [base | {"state": "removed"}]})
        self.check()

    def test_retained_link_accepts_only_a_proved_missing_regular_target(self):
        self.add_capture_files()
        self.inventory[:] = [
            row for row in self.inventory if row.get("source_locator") != BASE + "/sample"]
        self.descriptors[:] = [row for row in self.descriptors if row["descriptor"]["relativePath"] != BASE + "/sample"]
        for family, ident in (("source_capture", "tree"), ("manifest", "nested")):
            self.absence(family, ident, "tree:sample", "managed_file_loss")
        fields = ["source_capture:tree", BASE + "/sample", "file", DIGEST, "3", "0", ""]
        self.insert("metadata", "storage-managed-loss:" + sha("\0".join(fields).encode()),
                    format=1, authority=fields[0], record_id="tree", relative_path=fields[1],
                    project_id=PROJECT, task_id=TICKET, kind="file", executable=False,
                    expected_sha256=DIGEST, expected_size=3)
        captured = self.work / BASE
        captured.mkdir(parents=True)
        (captured / "link").symlink_to("sample")
        missing = self.check().missing_files
        self.assertEqual(missing, {BASE + "/sample": None})
        with Directory(self.work) as root:
            rows = read_managed(root, {"format": 1, "objects": self.descriptors[:1]}, "", missing_files=missing)
            self.assertEqual(len(rows), 1)
            with self.assertRaisesRegex(Refusal, "link target has no inventory entry"):
                read_managed(root, {"format": 1, "objects": self.descriptors[:1]}, "")

    def test_retained_link_follows_only_a_proved_missing_intermediate(self):
        intermediate, leaf = "lost-link", "leaf"
        link_sha = sha(leaf.encode())
        self.insert("source_capture", "tree", id="tree", project_id=PROJECT, snapshot_path=BASE, files=[
            dict(path="retained", kind="symlink", target=intermediate, sha256=sha(intermediate.encode())),
            dict(path=intermediate, kind="symlink", target=leaf, sha256=link_sha),
            dict(path=leaf, kind="file", sha256=DIGEST, size=3),
        ])
        self.file("source_capture", "tree", "tree:retained", BASE + "/retained", kind="symlink",
                  sha256=sha(intermediate.encode()), bytes=str(len(intermediate)))
        self.descriptors[0]["descriptor"]["linkTarget"] = intermediate
        self.file("source_capture", "tree", "tree:leaf", BASE + "/leaf")
        self.absence("source_capture", "tree", "tree:" + intermediate, "managed_file_loss")
        facts = ["source_capture:tree", BASE + "/" + intermediate, "symlink", link_sha, "", "0", leaf]
        key = "storage-managed-loss:" + sha("\0".join(facts).encode())
        self.insert("metadata", key, format=1, authority=facts[0], record_id="tree", relative_path=facts[1],
                    project_id=PROJECT, task_id=TICKET, kind="symlink", executable=False,
                    expected_sha256=link_sha, link_target=leaf)
        captured = self.work / BASE
        captured.mkdir(parents=True)
        (captured / leaf).write_bytes(b"one")
        (captured / "retained").symlink_to(intermediate)
        with Directory(self.work) as root:
            self.assertEqual(len(read_managed(root, self.bundle.capture.manifest, "",
                                              missing_files=self.check().missing_files)), 2)
        self.db.execute("DELETE FROM metadata WHERE key=?", (key,))
        with self.assertRaisesRegex(Refusal, "SQLite managed loss receipt missing"):
            self.check()

    def test_retained_storage_file_roles_use_distinct_sqlite_paths(self):
        self.insert("storage_job", "media", kind="attachment_import", state="staging",
                    attachment_owner_id="owner", objects=[
                        dict(final="objects/recovered", representation="preview", sha256=DIGEST, size=3)])
        self.absence("storage_job", "media", "", "uncommitted_media_capture_staging_excluded")
        self.file("storage_job", "media", "uncommitted_recovery:preview", "objects/recovered")
        paths = ("objects/pending", "objects/retained")
        self.insert("storage_job", "cleanup", kind="ticket_object_delete", objects=[
            dict(relative_path=path, state=state, sha256=DIGEST, size=3, kind="file")
            for path, state in zip(paths, ("pending", "retained"))])
        for path in paths:
            self.file("storage_job", "cleanup", "pending_deletion", path)
        self.check()
        for index in (1, 2, 3):
            saved = self.inventory.pop(index)
            with self.assertRaisesRegex(Refusal, "authority missing"):
                self.check()
            self.inventory.insert(index, saved)

    def test_recovered_originals_stay_private_and_cleaned_originals_stay_absent(self):
        facts = dict(mode="managed", path="objects/original", sha256=DIGEST, size=3)
        self.insert("attachment", "pending", **facts, availability="original_cleanup_pending",
                    original_removal_receipt_id="receipt")
        self.insert("attachment", "loss", **facts, availability="original_missing",
                    original_loss={"last_known_sha256": DIGEST, "last_known_size": 3,
                                   "found_at": "2026-12-01T20:00:00Z"})
        self.insert("attachment", "cleaned", **facts, availability="original_cleaned")
        self.file("attachment", "pending", "original", "objects/original")
        self.file("attachment", "loss", "original", "objects/original")
        self.absence("attachment", "cleaned", "", "original_cleaned")
        final = dict(representation="original", stage="staging/attachment-imports/staged",
                     final="objects/interrupted", size=3, sha256=DIGEST)
        self.insert("storage_job", "interrupted", kind="attachment_import", state="staging", objects=[final])
        self.absence("storage_job", "interrupted", "stage:original", "pending_not_materialized")
        self.file("storage_job", "interrupted", "final:original", "objects/interrupted")
        self.assertEqual(self.check().private_refs, {
            ("attachment", "pending", "original"), ("attachment", "loss", "original"),
            ("storage_job", "interrupted", "final:original"),
        })
        self.file("attachment", "cleaned", "original", "objects/original")
        with self.assertRaisesRegex(Refusal, "unmatched SQLite association"):
            self.check()

    def test_finalized_import_needs_one_original_and_its_exact_loss_receipt(self):
        final = "objects/final"
        original = dict(representation="original", stage="staging/attachment-imports/staged",
                        final=final, size=3, sha256=DIGEST)
        self.insert("storage_job", "finalized", kind="attachment_import", state="finalized", objects=[])
        with self.assertRaisesRegex(Refusal, "requires one original"):
            self.check()
        self.db.execute("DELETE FROM records WHERE id='finalized'")
        self.insert("storage_job", "finalized", kind="attachment_import", state="finalized", objects=[original])
        self.absence("storage_job", "finalized", "stage:original", "pending_not_materialized")
        self.absence("storage_job", "finalized", "final:original", "managed_file_loss")
        with self.assertRaisesRegex(Refusal, "SQLite managed loss receipt missing"):
            self.check()
        facts = ["storage_job:finalized:final:original", final, "file", DIGEST, "3", "0", ""]
        self.insert("metadata", "storage-managed-loss:" + sha("\0".join(facts).encode()),
                    format=1, authority=facts[0], record_id="finalized", relative_path=final,
                    project_id=PROJECT, task_id=TICKET, kind="file", executable=False,
                    expected_sha256=DIGEST, expected_size=3)
        self.check()

    def check(self):
        return source_references(self.bundle, self.db)
