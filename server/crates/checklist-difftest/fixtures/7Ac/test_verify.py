"""7Ac local fixtures. A PostgreSQL/Garage exercise needs an explicit L2 profile."""

from contextlib import closing, nullcontext
from copy import deepcopy
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from bundle import Bundle
from inventory_streams import FILES, MANAGED, SEAL_FIELDS
from sealed_inventory import write_stream
from capture import open_capture
from evidence import Directory, Refusal, canonical, decode, sha
from garage import expected_objects
from projections import Ledger
from record_contract import FAMILIES
from source_preflight import scan_source
from streams import check_staged, project_source, source_counts, source_line
from verify import fixed_p256, verify, verification_binding


FIXTURE = Path(__file__).resolve().parent.parent / "7Aa" / "make_capture.py"
HEX = "0" * 64


class Fixture(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.work = Path(temporary.name).resolve()

    def legacy(self, case):
        root = self.work / case
        result = subprocess.run(["python3", "-B", str(FIXTURE), str(root), case],
                                check=True, capture_output=True, text=True, timeout=30)
        return root / "capture", root / "fence.json", result.stdout.strip()


class CaptureTests(Fixture):
    def test_capture_cases_isolate_the_unrepresentable_message_id(self):
        for case in ("normal", "valid", "compact-2", "compact-3", "embedded-nul-id"):
            with self.subTest(case=case), open_capture(*self.legacy(case)) as capture, capture.sqlite() as db:
                ids = [ident for ident, in db.execute("SELECT id FROM records WHERE type='message' ORDER BY id")]
                expected = ["fixture-message", "m-a", "m-é", "m-é", "m-🧾"]
                if case == "embedded-nul-id":
                    expected.insert(2, "m-a\0z")
                self.assertEqual(ids, expected)
                if case == "embedded-nul-id":
                    with self.assertRaisesRegex(Refusal, "U[+]0000"):
                        scan_source(db).finish()

    def test_capture_sqlite_rejects_non_table_sources_and_unbounded_operations(self):
        from capture import collation, configure_capture_read

        legacy = FIXTURE.with_name("schema.sql").read_text()
        with closing(sqlite3.connect(":memory:")) as db:
            db.create_collation("checklist_storage_v2", collation)
            db.executescript(legacy)
            configure_capture_read(db)
            self.assertEqual(db.execute("SELECT count(*) FROM records").fetchone(), (0,))
            for sql in ("ATTACH ':memory:' AS other", "PRAGMA user_version=7", "SELECT random()",
                        "DELETE FROM records", "SELECT * FROM temp.sqlite_schema"):
                with self.subTest(sql=sql), self.assertRaises(sqlite3.DatabaseError):
                    db.execute(sql)
        with closing(sqlite3.connect(":memory:")) as db:
            db.create_collation("checklist_storage_v2", collation)
            db.executescript(legacy + "CREATE VIEW unexpected AS SELECT * FROM records;")
            with self.assertRaisesRegex(Refusal, "plain legacy tables"):
                configure_capture_read(db)

    def test_formats_and_sqlite_high_water(self):
        for case in ("normal", "compact-2", "compact-3"):
            with self.subTest(case=case), open_capture(*self.legacy(case)) as capture:
                material = capture.material()
                self.assertEqual(material["managed_files"], 3)
                self.assertEqual(material["database"], capture.manifest["databaseSHA256"])
                with capture.sqlite() as db:
                    counts, records, head, allocated = source_counts(db)
                    self.assertGreater(counts["cursors"], 0)
                    self.assertEqual(len(records), 64)
                    self.assertGreater(allocated, head)
                    self.assertEqual(allocated, 9_007_199_254_740_993)
                    with self.assertRaises(sqlite3.DatabaseError):
                        db.execute("DELETE FROM records")

    def test_capture_failure_uses_exact_read(self):
        for case in ("ancestor-symlink", "file-symlink", "missing-file", "wrong-bytes", "db-digest", "wal",
                     "fifo", "link-escape"):
            with self.subTest(case=case), open_capture(*self.legacy(case)) as capture:
                with self.assertRaises((Refusal, OSError)):
                    capture.material()

    def test_fence_substitution_and_sqlite_identity(self):
        inputs = self.legacy("normal")
        try:
            with open_capture(*inputs):
                inputs[1].rename(inputs[1].with_name("original-fence"))
                inputs[1].write_bytes(inputs[1].with_name("original-fence").read_bytes())
        except Refusal:
            pass
        else:
            self.fail("a replacement fence with the same text was accepted")
        with open_capture(*self.legacy("foreign-fence")) as capture:
            with self.assertRaisesRegex(Refusal, "identity"):
                with capture.sqlite():
                    pass


class ProjectionTests(Fixture):
    def test_cleanup_head_keeps_fraction_in_ledger(self):
        from decimal import Decimal
        from source_bundle import entry

        stub = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        with closing(Ledger(":memory:", stub)) as ledger:
            ledger.expect("records", "project", record("project", "fixture-project", {"name": "Synthetic project"}))
            planning = decode(b'{"limits":[{"maximum":1.25}]}')
            passes = decode(b'[{"bytes":1.25,"result":"pass"}]')
            for label, value in (("ticket-cleanup-planning:", planning), ("ticket-cleanup-pass-results:", passes)):
                ledger.expect("metadata", label, entry(label + "fixture-project", {"value": value}))
            ledger.complete()
            head = ledger.expected_row("project_cleanup_heads", "fixture-project")
            self.assertEqual(head["planning"]["limits"][0]["maximum"], Decimal("1.25"))
            self.assertEqual(head["pass_results"][0]["bytes"], Decimal("1.25"))

    def test_staged_command_ordinal_remains_in_sealed_bytes_only(self):
        line = {"key": ["owner", "command"], "source_ordinal": "4"}
        data = canonical(line) + b"\n"
        staged = [1, canonical(["commands", line["key"]]).hex(), None, data[:-1].hex()]
        check_staged(staged, data, line, "commands", 1)
        staged[2] = 4
        with self.assertRaises(Refusal):
            check_staged(staged, data, line, "commands", 1)

    def test_projected_cleanup_markers_and_managed_loss_keep_source_evidence(self):
        from source_bundle import entry

        stub = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        with closing(Ledger(self.work / "ledger.sqlite", stub)) as ledger:
            ledger.expect("records", "project", record("project", "fixture-project", {"name": "Synthetic project"}))
            ledger.expect("records", "task", record("task", "ticket", {"title": "Synthetic ticket"}))
            ledger.expect("records", "storage_job", record("storage_job", "job", {
                "state": "complete", "kind": "ticket_object_delete", "selected_bytes": "9007199254740993",
                "processed_count": 1, "cleared_bytes": 17, "summary": {"removed_bytes": 17},
                "objects": [{"size": 17, "sha256": HEX, "state": "removed"}],
            }))
            ledger.expect("metadata", "ticket-cleanup-backup-seen:",
                          entry("ticket-cleanup-backup-seen:job", {"value": "123"}))
            ledger.expect("metadata", "ticket-cleanup-copy-retry-seen:",
                          entry("ticket-cleanup-copy-retry-seen:job", {"value": True}))
            loss = {"record_id": "attachment", "family": "attachment_preview", "project_id": "fixture-project", "task_id": "ticket",
                    "relative_path": "objects/example", "found_at": "2026-12-01T20:00:00Z"}
            ledger.expect("metadata", "storage-managed-loss:", entry("storage-managed-loss:example", {"value": loss}))
            ledger.expect("metadata", "storage-managed-loss:", entry("storage-managed-loss:retired", {
                "value": loss | {"task_id": "retired"},
            }))
            ledger.expect("metadata", "ticket-cleanup-first:",
                          entry("ticket-cleanup-first:fixture-project", {"value": "retired-job"}))
            ledger.complete()
            job = ledger.expected_row("storage_jobs", "job")
            self.assertEqual(job["legacy_backup_seen_rowid"], 123)
            self.assertTrue(job["legacy_copy_retry_consumed"])
            self.assertEqual((job["selected_bytes"], job["cleared_bytes"], job["processed_count"]),
                             (9007199254740993, 17, 1))
            descriptor = ledger.expected_row("storage_job_items", "job", "objects", 0)
            self.assertEqual((descriptor["size"], descriptor["sha256"]), (17, HEX))
            history = ledger.expected_row("workflow_records", "storage-managed-loss:example")
            self.assertEqual((history["project_id"], history["task_id"]), ("fixture-project", "ticket"))
            self.assertEqual(history["_body"], sha(canonical(loss)))
            self.assertIsNone(ledger.expected_row("workflow_records", "storage-managed-loss:retired")["task_id"])
            head = ledger.expected_row("project_cleanup_heads", "fixture-project")
            self.assertIsNone(head["first_receipt_id"])
            self.assertEqual(ledger.expected_row("internal_receipts", "ticket-cleanup-first:fixture-project")["state"],
                             "unresolved")

    def test_archive_job_binds_exact_preview_and_projects_originals(self):
        stub = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        with closing(Ledger(self.work / "ledger.sqlite", stub)) as ledger:
            common = {"task_id": "ticket", "task_revision": 2, "settings_revision": 3}
            preview = common | {"cleanup_preview_id": "preview", "plan_fingerprint": HEX,
                                "cleanup_job_plan_sha256": HEX, "created_at": "2026-12-01T20:00:00Z"}
            ledger.expect("records", "cleanup_preview", record("cleanup_preview", "preview-row", preview))
            ledger.expect("records", "cleanup_preview", record("cleanup_preview", "other-row",
                          preview | {"settings_revision": 4}))
            job = common | {"preview_id": "preview", "plan_sha256": HEX, "state": "suspended",
                            "enqueued_at_ms": 1796155200000, "not_before_ms": 1796155230120,
                            "items": [{"state": "removed", "logical_bytes": 17, "sha256": HEX},
                                      {"state": "suspended", "logical_bytes": 23, "failure_code": "identityChanged"}]}
            ledger.expect("records", "cleanup_job", record("cleanup_job", "job", job))
            ledger.complete()
            row = ledger.expected_row("storage_jobs", "job")
            self.assertEqual(row["kind"], "archive_cleanup")
            self.assertEqual([row[field] for field in ("selected_bytes", "retained_bytes", "cleared_bytes",
                                                      "item_count", "processed_count")], [40, 23, 17, 2, 1])
            original = ledger.expected_row("storage_job_items", "job", "originals", 1)
            self.assertEqual((original["size"], original["reason"]), (23, "identityChanged"))
            self.assertEqual(ledger.expected_row("cleanup_previews", "fixture-project", "preview-row")["applied_job_id"], "job")
            self.assertIsNone(ledger.expected_row("cleanup_previews", "fixture-project", "other-row")["applied_job_id"])

    def test_ordinary_descriptor_pages_and_cursor(self):
        from source_bundle import entry

        stub = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        with closing(Ledger(self.work / "ledger.sqlite", stub)) as ledger:
            ledger.expect("records", "storage_job", record("storage_job", "paged", {
                "kind": "ticket_object_delete", "state": "pending", "descriptor_page_generation": "generation",
                "descriptor_page_prefix": "page:", "descriptor_count": 2, "objects": [],
            }))
            for offset in range(2):
                page = f"page:{offset:016x}"
                ledger.expect("records", "storage_job", record("storage_job", page, {
                    "cause": "descriptor_page", "page_parent": "paged", "page_generation": "generation",
                    "page_offset": offset, "objects": [{"size": offset + 8, "sha256": HEX, "state": "retained"}],
                }))
                ledger.expect("metadata", "ticket-cleanup-backup-seen:",
                              entry("ticket-cleanup-backup-seen:" + page, {"value": str(43 + offset)}))
            ledger.expect("records", "storage_job", record("storage_job", "cursor", {"kind": "archive_cleanup_cursor"}))
            ledger.complete()
            self.assertEqual(ledger.expected_row("storage_jobs", "paged")["item_count"], 2)
            self.assertEqual(ledger.expected_row("storage_job_items", "paged", "objects", 1)["size"], 9)
            page = ledger.expected_row("storage_job_descriptor_pages", "fixture-project", "paged", "page:0000000000000001")
            self.assertEqual((page["legacy_backup_seen_rowid"], page["first_item"]), (44, 1))
            with self.assertRaisesRegex(Refusal, "missing verified storage_jobs"):
                ledger.expected_row("storage_jobs", "cursor")

    def test_finalized_original_and_catalog_history(self):
        from garage import check_finalized_original
        from source_bundle import entry

        link = [None, "fixture-project", "ticket", "attachment", "storage_job", "job", "final:original",
                "17", HEX]
        body = {"kind": "attachment_import", "state": "finalized",
                "objects": [{"representation": "original", "size": 17, "sha256": HEX}]}
        check_finalized_original(link, body)
        for changed in ({"attachment_owner_id": "new-owner"}, {"state": "pending"},
                        {"objects": body["objects"] + body["objects"]},
                        {"objects": [{"representation": "original", "size": 19, "sha256": HEX}]}):
            with self.subTest(changed=changed), self.assertRaises(Refusal):
                check_finalized_original(link, body | changed)
        stub = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        with closing(Ledger(self.work / "ledger.sqlite", stub)) as ledger:
            catalog = {"sha256": HEX, "size": 17, "object_count": 2}
            key = "backup-historical-catalog:fictional"
            ledger.expect("metadata", "backup-historical-catalog:", entry(key, {"value": catalog}))
            ledger.complete()
            self.assertEqual(ledger.expected_row("internal_receipts", key)["_body"], sha(canonical(catalog)))

    def test_epic_proof_tracks_literal_body_and_source_eligibility(self):
        from epic_references import token_digest
        from types import SimpleNamespace

        stub = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        with closing(Ledger(self.work / "ledger.sqlite", stub, epic_ids=["epic"])) as ledger:
            ledger.record_epic_source("record", "ticket", "p", "payload_too_large",
                                      {"nested": [{"epic": "literal-key", "id": "ticket"}]})
            unproven = ledger.expected_row("epic_unproven_sources", "record", "ticket", "p")
            self.assertEqual(unproven["reason"], "payload_too_large")
            ledger.expected_epic_trigger("tickets", {"id": "ticket", "project_id": "p", "epic_id": "epic"},
                                         {"_epic_bytes": 123})
            key = "source:" + sha(b'["tickets", "ticket"]')
            rows = [
                ("record", "ticket", "p", 1, token_digest(["epic"])),
                ("record", key, "p", 6, token_digest(["epic", "epic_id", "id", "p", "project_id", "ticket"])),
            ]
            count, _ = ledger.epic_references.verify(SimpleNamespace(rows=lambda _: iter(rows)))
            self.assertEqual(count, 7)

    def test_source_record_and_postgres_staging(self):
        with open_capture(*self.legacy("normal")) as capture, capture.sqlite() as db:
            line = source_ticket()
            self.assertEqual(source_line(db, "records", "task", line)[0], "task")
            data = canonical(line) + b"\n"
            staged = [1, canonical(["records", ["fixture-task"]]).hex(), line["source_ordinal"], data[:-1].hex()]
            staged[2] = int(staged[2])
            check_staged(staged, data, line, "records", 1)
            staged[2] += 1
            with self.assertRaisesRegex(Refusal, "ordinal"):
                check_staged(staged, data, line, "records", 1)
            line["body"]["data"]["title"] = "Wrong"
            with self.assertRaisesRegex(Refusal, "payload"):
                source_line(db, "records", "task", line)

    def test_complete_source_verification_and_receipt(self):
        from source_bundle import make
        profile = make(self.work / "minimal")
        result = verify(profile, source_only=True)
        self.assertEqual(result["status"], "source_verified")
        self.assertEqual(sum(row["rows"] for row in result["families"]), 7)
        stream = Path(profile["bundle"]) / "records" / "records--task.ndjson"
        stream.write_bytes(stream.read_bytes().replace(b"Synthetic task", b"Invented task "))
        with self.assertRaisesRegex(Refusal, "payload"):
            verify(profile, source_only=True)

    def test_every_record_family_rejects_a_changed_source_field(self):
        from source_bundle import entry
        from streams import ORDERED

        with closing(sqlite3.connect(":memory:")) as db:
            db.execute("CREATE TABLE records (id,type,project_id,revision,data)")
            for ordinal, family in enumerate(sorted(FAMILIES), 1):
                ident = f"fixture-{family}"
                body = {"id": ident, "revision": 1, "project_id": "p", "state": "kept"}
                db.execute("INSERT INTO records VALUES (?,?,?,1,?)", (ident, family, "p", canonical(body).decode()))
                line = entry(ident, {"project_id": "p", "data": body}, revision=1,
                             order=str(ordinal) if family in ORDERED else None, epic="valid")
                self.mutations_refused(db, "records", family, line, "data", "state")

    def test_comparison_inventory_matches_migrated_schema(self):
        from projections import COLUMN_EXCLUSIONS, TABLES
        from target_checks import RELATION_EXCLUSIONS, SCHEMA_COLUMNS, SPECIAL_RELATIONS, VIEW_READS, verify_schema
        actual = migrated_schema()
        self.assertEqual(set(actual), SCHEMA_COLUMNS.keys() | RELATION_EXCLUSIONS.keys() | SPECIAL_RELATIONS.keys() | VIEW_READS.keys())
        self.assertEqual({name: actual[name][2] for name in SCHEMA_COLUMNS}, SCHEMA_COLUMNS)
        for (table, column), proof in COLUMN_EXCLUSIONS.items():
            self.assertIn(column, actual[table][2])
            self.assertTrue(proof.strip())
        self.assertLessEqual(set(TABLES), set(actual))
        rows = [(table, kind, column, parent) for table, (kind, parent, columns) in actual.items()
                for column in columns or {None}]
        db = type("SchemaRead", (), {"rows": staticmethod(lambda _sql: iter(rows))})()
        stub = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        with closing(Ledger(":memory:", stub)) as ledger:
            tables = ledger.tables
        verify_schema(db, tables)
        with self.assertRaisesRegex(Refusal, "no comparison route: tickets"):
            verify_schema(db, tables - {"tickets"})
        for drift in (("tags", "r", "unreviewed_field", None),
                      ("agents_received_rows", "r", "unreviewed_field", None),
                      *(("unknown_relation", kind, "a", None) for kind in ("r", "v", "m", "f", "S")),
                      ("extra_partition", "r", "seq", "events")):
            rows.append(drift)
            with self.subTest(drift=drift), self.assertRaisesRegex(Refusal, f"comparison rule: {drift[0]}"):
                verify_schema(db, tables)
            rows.pop()

    def test_later_unmapped_migration_names_its_schema_objects(self):
        from target_checks import check_schema

        actual = migrated_schema(
            "ALTER TABLE checklist.sessions ADD COLUMN later_proof jsonb;\n"
            "CREATE TABLE checklist.later_proof_attempts (\n    id uuid\n);"
        )
        with self.assertRaises(Refusal) as caught:
            check_schema(actual)
        for identity in ("later_proof_attempts", "sessions.later_proof"):
            self.assertIn(identity, str(caught.exception))

    def test_exact_source_dispositions_and_payloads(self):
        from source_bundle import entry

        with closing(sqlite3.connect(":memory:")) as db:
            db.executescript("""
                CREATE TABLE records (id,type,project_id,revision,data);
                CREATE TABLE metadata (key,value);
                CREATE TABLE events (seq,id,project_id,entity_id,actor,kind,occurred_at,data);
                CREATE TABLE commands (principal,command_id,digest,result);
            """)
            original = {"id": "t", "project_id": "p", "revision": 1, "title": "keep me",
                        "sort_order": 4, "token": "fictional"}
            db.execute("INSERT INTO records VALUES ('t','tag','p',1,?)", (canonical(original).decode(),))
            original.pop("token")
            line = entry("t", {"project_id": "p", "data": original}, revision=1,
                         order="1", epic="valid", state="redacted")
            self.mutations_refused(db, "records", "tag", line, "data", "title")

            payload = {"review_id": "review", "reason": "recorded"}
            columns = ("p", "t", "actor", "review_evidence_missing", "2026-12-01T20:00:00Z")
            db.execute("INSERT INTO events VALUES (1,'e',?,?,?,?,?,?)", (*columns, canonical(payload).decode()))
            event = entry("e", dict(zip(("project_id", "entity_id", "actor", "kind", "occurred_at"), columns))
                          | {"data": payload}, epic="valid")
            event["key"] = [1, "e"]
            self.mutations_refused(db, "events", "events", event, "data", "reason")
            unknown = deepcopy(event)
            unknown["disposition"] = "redacted"
            unknown["body"]["data"] = {"result_redacted": True, "reason": "unrecognized_event_variant"}
            with self.assertRaises(Refusal):
                source_line(db, "events", "events", unknown)
            db.execute("UPDATE events SET kind='future_event'")
            unknown["body"]["kind"] = "future_event"
            source_line(db, "events", "events", unknown)
            for changes in ({"result_redacted": 1}, {"result_redacted": False},
                            {"reason": "different"}, {"extra": True}):
                malformed = deepcopy(unknown)
                malformed["body"]["data"].update(changes)
                with self.subTest(changes=changes), self.assertRaises(Refusal):
                    source_line(db, "events", "events", malformed)

            db.execute("INSERT INTO records VALUES ('new','new_family','p',1,?)",
                       ('{"id":"new","project_id":"p","revision":1}',))
            with self.assertRaisesRegex(Refusal, "unknown source record family"):
                source_line(db, "records", "new_family", entry("new", {
                    "project_id": "p", "data": {"id": "new", "project_id": "p", "revision": 1},
                }, revision=1, epic="valid"))
            db.execute("INSERT INTO metadata VALUES ('new_family','{}')")
            with self.assertRaisesRegex(Refusal, "unknown source metadata family"):
                source_line(db, "metadata", "new_family", entry("new_family", {"value": {}}))

            db.execute("INSERT INTO metadata VALUES ('restore_receipt',?)",
                       (canonical({"state": "restored", "token": "fictional"}).decode(),))
            metadata = entry("restore_receipt", {"value": {"state": "restored"}}, state="redacted")
            self.mutations_refused(db, "metadata", "restore_receipt", metadata, "value", "state")

            for index, (original, expected, state) in enumerate((
                ({"data": {"title": "keep me"}}, {"data": {"title": "keep me"}}, "retained"),
                ({"data": {"title": "keep me", "base64": "AAAA"}}, {"data": {"title": "keep me"}}, "redacted"),
                ({"pruned": True, "retention_days": 30}, {"pruned": True, "retention_days": 30}, "tombstoned"),
                ({"attachment_read_expired": True}, {"attachment_read_expired": True}, "tombstoned"),
                ({"data": {"format": "checklist-store-snapshot", "status": "complete", "path": "/private/fixture"}},
                 {"data": {"format": "checklist-store-snapshot", "status": "complete"}}, "retained"),
            )):
                command = f"00000000-0000-4000-8000-{index:012x}"
                db.execute("INSERT INTO commands VALUES ('principal',?,?,?)", (command, HEX, canonical(original).decode()))
                line = entry(command, {"legacy_digest": HEX, "result": expected}, state=state, order=str(index + 1))
                line["key"].insert(0, "principal")
                source_line(db, "commands", state, line)
                for missing_or_wrong in (None, str(index + 2)):
                    with self.subTest(state=state, ordinal=missing_or_wrong), self.assertRaisesRegex(Refusal, "source order"):
                        source_line(db, "commands", state, line | {"source_ordinal": missing_or_wrong})
                wrong = deepcopy(line)
                wrong["disposition"] = "status_only"
                with self.assertRaises(Refusal):
                    source_line(db, "commands", "status_only", wrong)
                wrong = deepcopy(line)
                wrong["body"]["result"] = {}
                with self.assertRaises(Refusal):
                    source_line(db, "commands", state, wrong)

    def mutations_refused(self, db, table, label, line, parent, name):
        source_line(db, table, label, line)
        for action in ("remove", "null", "change"):
            with self.subTest(table=table, action=action), self.assertRaises(Refusal):
                invalid = deepcopy(line)
                item = invalid["body"][parent]
                if action == "remove":
                    del item[name]
                else:
                    item[name] = None if action == "null" else "changed"
                invalid["disposition"] = "redacted"
                source_line(db, table, label, invalid)

    def test_authority_cannot_survive_nested_projection(self):
        allowed = {"project_id": "fixture", "digest": HEX}
        self.assertEqual(project_source(allowed, "record"), allowed)
        self.assertEqual(project_source({"data": [{"claimToken": "fictional"}]}, "record"), {"data": [{}]})
        capability = "prefix mc1." + "A" * 43 + "= suffix"
        self.assertEqual(project_source({"data": [{"title": capability}, capability]}, "record"), {"data": [{}, None]})

    def test_each_mapped_family_and_ordered_identity(self):
        with open_capture(*self.legacy("normal")) as capture:
            self.assertEqual(FAMILIES, set(capture.manifest["recordFamilies"]))
        stub = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        with closing(Ledger(self.work / "ledger.sqlite", stub)) as ledger:
            session = record("session", "agent", {"provider": "codex", "installation": "synthetic",
                                                   "authorization_generation": "generation-B",
                                                   "project_ids": ["second", "first"]})
            ledger.expect("records", "session", session)
            delivery = record("delivery", "delivery", {"message_id": "message", "recipient_session_id": "agent",
                              "recipient_authorization_generation": "generation-A", "state": "queued"}, "12")
            ledger.expect("records", "delivery", delivery)
            ledger.complete()
            fields = {"session_id": "agent", "inbox_ordinal": 0, "generation": 3, "status": "fenced", "workspace_id": None}
            with self.assertRaisesRegex(Refusal, "project_id"):
                ledger.match("session_projects", ledger_layout("session_projects"), fields | {"project_id": "first"})
            ledger.match("session_projects", ledger_layout("session_projects"), fields | {"project_id": "second"})
            with self.assertRaisesRegex(Refusal, "duplicate"):
                ledger.match("session_projects", ledger_layout("session_projects"), fields | {"project_id": "second"})

    def test_projection_detects_changed_target_title(self):
        stub = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        with closing(Ledger(self.work / "ledger.sqlite", stub)) as ledger:
            source = record("task", "t", {"title": "original", "tag_ids": ["a"]}, "7")
            ledger.expect("records", "task", source)
            row = {"project_id": "fixture-project", "title": "altered", "id": "t", "revision": 1,
                   "storage_order": 7, "assigned_owner": False, "archived": False, "trashed": False, "purged": False,
                   "kind": "work", "readiness": "draft", "priority": "normal",
                   "details": source["body"]["data"] | {"planned_assignee": None}}
            with self.assertRaisesRegex(Refusal, "title"):
                ledger.match("tickets", ledger_layout("tickets"), NullFields(row))
            row.update(title="original", details=source["body"]["data"])
            ledger.match("tickets", ledger_layout("tickets"), NullFields(row))
            ledger.match("ticket_tags", ledger_layout("ticket_tags"),
                         {"project_id": "fixture-project", "ticket_id": "t", "tag_id": "a"})

    def test_scope_digest_and_canonical_promotion_signature_shape(self):
        proof = b"\x30\x06\x02\x01\x01\x02\x01\x02"
        self.assertEqual(fixed_p256(proof), bytes(31) + b"\x01" + bytes(31) + b"\x02")
        with self.assertRaises(Refusal):
            fixed_p256(proof + b"junk")
        self.assertEqual(canonical([1e-7, 1e-6, 1e20, 1e21, 0.000008, -0.0]),
                         b"[1e-7,0.000001,100000000000000000000,1e+21,0.000008,0]")

    def test_redacted_unknown_event_must_be_owner_only(self):
        from source_bundle import entry
        from streams import UNKNOWN_EVENT

        stub = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        at = "2026-12-01T20:00:00Z"
        with closing(Ledger(self.work / "ledger.sqlite", stub)) as ledger:
            event = entry("e", {"project_id": "p", "entity_id": None, "actor": "a", "kind": "future_event",
                               "occurred_at": at, "data": UNKNOWN_EVENT}, state="redacted", epic="valid")
            event["key"] = [1, "e"]
            ledger.event(event)
            raw = {"id": "e", "seq": 1, "occurred_at": at, "project_id": "p", "kind": "future_event",
                   "entity_id": None, "actor": "a", "payload": UNKNOWN_EVENT}
            for visibility in ("project", "conversation"):
                with self.assertRaisesRegex(Refusal, "visibility"):
                    ledger.match("events", ledger_layout("events"), NullFields(raw | {"visibility": visibility}))
            ledger.match("events", ledger_layout("events"), NullFields(raw | {"visibility": "owner"}))

    def test_received_rows_include_both_exact_receipt_routes(self):
        from received import verify_received

        rows = [
            {"project_id": "p", "sort_id": "d:delivery", "visible": True,
             "receipt": {"state": "quarantined", "transport_outcome": "unknown"}},
            {"project_id": "p", "sort_id": "r:message:1", "visible": False,
             "receipt": {"state": "not_delivered_binding_stale", "routing_id": "r:message:1"}},
        ]
        pairs = [[side, row] for row in rows for side in (0, 1)]

        def verify_pairs(values):
            db = type("ReceivedRead", (), {"rows": staticmethod(lambda _query: iter(values))})()
            return verify_received(db)

        self.assertEqual(verify_pairs(pairs)["rows"], 2)
        for at in (0, 2):
            changed = pairs.copy()
            changed[at] = [0, changed[at][1] | {"receipt": {}}]
            for broken in (changed, pairs[:at] + pairs[at + 1:]):
                with self.assertRaisesRegex(Refusal, "Received row or receipt"):
                    verify_pairs(broken)

    def test_each_derived_row_requires_exact_membership_counts_and_clocks(self):
        from derived import DERIVED_READS, VIEW_READS, verify_derived
        from types import SimpleNamespace

        expected = {
            "media_terminal_links": dict(project_id="p", round_id="r", task_id="t", linked_at="-infinity", unlinked_at=None, ref_count=2),
            "agents_roster_sessions": dict(project_id="p", session_id="s", machine_id="unknown", is_current=False, verified_seen=None, item={"state": "fenced"}),
            "agents_roster_computers": dict(project_id="p", machine_id="unknown", label="Computer unknown", contact=None),
            "agents_ticket_recipients": dict(project_id="p", task_id="t", recipient="s", copies=2),
            "event_fence_counters": dict(project_id="p", family="", max_seq=2, project_max_seq=2, owner_max_seq=2, event_count=2),
            "ticket_category_counters": dict(project_id="p", bucket="open", status_category="queued", ticket_count=2),
            "cleanup_backup_generations": dict(id="b", cleanup_proof_order=2),
            "operation_semantic_commits": dict(operation_id="o", principal="p", command_id="c", receipt_state="succeeded", replay_until=None),
            "media_deletion_journal_members": dict(job_id="j", section="delete_records",
                                                  id="member", kind="media_item", target=True, source_id="source:a"),
        }

        def run(mutation=None):
            def rows(sql):
                name = next(name for name in expected if f"FROM checklist.{name} actual" in sql)
                row = expected[name]
                if mutation is None or name != mutation[0]:
                    return iter(([0, row], [1, row]))
                field = mutation[1]
                actual = [] if field is None else [[0, row | {field: "changed"}]]
                return iter([*actual, [1, row]])
            return verify_derived(SimpleNamespace(rows=rows))

        self.assertEqual(set(run()), DERIVED_READS.keys() | VIEW_READS.keys())
        for name, row in expected.items():
            for field in (None, *row):
                with self.subTest(relation=name, field=field), self.assertRaisesRegex(Refusal, name):
                    run((name, field))

    def test_command_deadlines_match_source_marks_or_remain_unset(self):
        from datetime import datetime, timedelta, timezone
        from retention import command_deadline, command_marks
        from source_bundle import entry

        now = datetime.now(timezone.utc)
        captured = (now - timedelta(days=3)).isoformat()
        stub = type("BundleProof", (), {"manifest": {"managed_inventory": [], "source_incarnation": "source",
                                                     "captured_at": captured}})()
        with closing(sqlite3.connect(":memory:")) as db, closing(Ledger(self.work / "ledger.sqlite", stub)) as ledger:
            db.execute("CREATE TABLE metadata (key,value)")
            db.execute("INSERT INTO metadata VALUES ('command_retention_marks','[[1796155200.125,2],[1796158800,8]]')")
            marks = command_marks(db)
            self.assertEqual(command_deadline(marks, "2"), "2026-12-31T20:00:00.125000+00:00")
            self.assertEqual(command_deadline(marks, "3"), "2026-12-31T21:00:00.000000+00:00")
            self.assertIsNone(command_deadline(marks, "9"))
            with self.assertRaises(Refusal):
                command_deadline(marks, None)
            for index, wanted in enumerate((command_deadline(marks, "2"), None)):
                ident = f"00000000-0000-4000-8000-{index:012x}"
                result = {"data": {"label": "retained"}}
                line = entry(ident, {"legacy_digest": HEX, "result": result})
                line["key"].insert(0, "principal")
                ledger.command(line, wanted)
                raw = ledger.expected_row("commands", "principal", ident)
                raw.update(result=result, protected_refcount=0)
                plausible = (now + timedelta(days=29)).isoformat()
                with self.assertRaisesRegex(Refusal, "replay_until"):
                    ledger.match("commands", ledger_layout("commands"), NullFields(raw | {"replay_until": plausible}))
                ledger.match("commands", ledger_layout("commands"), NullFields(raw))
        self.assertEqual(canonical({"\ue000": 1, "\U00010000": 2}), '{"\U00010000":2,"\ue000":1}'.encode())


def migrated_schema(*later_migrations):
    actual = {}
    kinds = {"TABLE": "r", "SEQUENCE": "S", "VIEW": "v", "MATERIALIZED VIEW": "m"}
    create_re = r"(?im)^CREATE (TABLE|SEQUENCE|VIEW|MATERIALIZED VIEW) (?:checklist\.)?(\w+)"
    drop_re = r"(?im)^DROP (?:TABLE|SEQUENCE|VIEW|MATERIALIZED VIEW) (?:IF EXISTS )?(?:checklist\.)?(\w+)"
    for source in (*(p.read_text() for p in sorted((FIXTURE.parents[3] / "checklist-store-core/migrations").glob("*.sql"))), *later_migrations):
        for kind, name in re.findall(create_re, source): actual[name] = [kinds[kind], None, set()]
        for name, body in re.findall(r"(?im)^CREATE TABLE (?:checklist\.)?(\w+) \((.*?)\n\)(?:;| PARTITION)", source, re.S):
            fields = (token.strip().split()[0] for token in re.split(r",(?![^()]*\))", body) if token.strip())
            actual[name][2].update(field for field in fields if re.fullmatch(r"[a-z][a-z_0-9]*", field))
            for column in re.findall(r"(?im)^\s*(\w+) [^\n]*\bGENERATED (?:ALWAYS|BY DEFAULT) AS IDENTITY\b", body):
                actual[f"{name}_{column}_seq"] = ["S", None, {"last_value", "log_cnt", "is_called"}]
        for name, body in re.findall(r"(?ims)^ALTER TABLE (?:checklist\.)?(\w+)\s+(.*?);", source):
            actual[name][2].update(re.findall(r"(?i)ADD COLUMN (\w+)", body))
        for name in re.findall(drop_re, source): actual.pop(name, None)
    actual["events"][0], actual["events_default"][1:] = "p", ("events", actual["events"][2])
    return actual


class NullFields(dict):
    def __missing__(self, _key):
        return None


def ledger_layout(table):
    from projections import TABLES
    return TABLES[table]


def source_ticket():
    # make_capture.py inserts one record for each family in registry order.
    position = FIXTURE.with_name("families.txt").read_text().split().index("task") + 1
    return record("task", "fixture-task", {"title": "Synthetic task", "planned_assignee": {"kind": "owner"}}, str(position))


def record(_family, ident, fields, order=None):
    body = {"id": ident, "project_id": "fixture-project", "revision": 1} | fields
    return {"key": [ident], "revision": 1, "source_ordinal": order, "source_epic_payload": "valid",
            "disposition": "retained", "body": {"project_id": "fixture-project", "data": body}}


def sample_bundle(root, capture, version=1):
    """Build one sealed synthetic inventory from published test descriptors."""
    root.mkdir()
    (root / "managed").mkdir()
    families = [{"table": "records", "label": label, "counts": {}, "path": None, "sha256": sha(b"")}
                for label in sorted(FAMILIES)]
    families += [{"table": table, "label": label, "counts": {}, "path": None, "sha256": sha(b"")}
                 for table, label in (("events", "events"), ("sqlite_sequence", "events"), ("cursors", "excluded"))]
    entries, blobs = [], {}
    for loc, kind, exe, size, digest, refs in capture_files(capture):
        file = {"path": "managed/" + digest, "bytes": str(size), "sha256": digest, "record_count": 0}
        blobs[digest] = file
        for reference in refs:
            family, ident, role = reference.split(":", 2)
            entries.append({"source": {"family": family, "source_ref": ident, "representation": role,
                                       "project_id": "fixture-project", "ticket_id": "fixture-task"},
                            "state": "captured", "source_locator": loc, "kind": kind, "executable": exe,
                            "bytes": str(size), "sha256": digest, "locator": file["path"]})
    entries.append({"source": {"family": "source_execution", "source_ref": "fixture-source_execution",
                               "representation": "", "project_id": "fixture-project", "ticket_id": None},
                    "state": "excluded", "reason": "output_not_recorded", "bytes": None, "sha256": None, "locator": None})
    manifest = {"families": families, "files": list(blobs.values()), "managed_inventory": entries,
                "source_fence_id": capture.marker["fence_id"], "source_incarnation": capture.marker["source_incarnation"],
                "source_fingerprint": capture.fingerprint(), "format": "checklist-move", "version": 1,
                "exporter_build": "synthetic", "schema_version": 6, "event_head": "0",
                "sqlite_event_high_water": "0", "captured_at": capture.marker["captured_at"]}
    if version == 2:
        (root / "inventory").mkdir()
        manifest["version"] = version
        manifest["files"] = write_stream(root, FILES, sorted(blobs.values(), key=lambda file: file["path"]))
        entries.sort(key=lambda item: canonical(tuple(item["source"][key] for key in (
            "family", "source_ref", "representation", "project_id", "ticket_id")) + (None,)))
        manifest["managed_inventory"] = write_stream(root, MANAGED, entries)
    manifest["source_snapshot_id"] = sha(canonical({key: manifest[key] for key in SEAL_FIELDS}))
    content = canonical(manifest) + b"\n"
    (root / "manifest.json").write_bytes(content)
    return sha(content)


def capture_files(capture):
    from capture import read_managed
    with Directory(capture.root) as directory:
        return read_managed(directory, capture.manifest)


class IdentityTests(Fixture):
    def test_binding_covers_run_namespace_and_verifier_build(self):
        basis = {"projected": HEX, "namespace_sha256": HEX, "verification_run": "run", "verifier_build": HEX}
        for field in basis:
            wrong = basis | {field: ("new" if field == "verification_run" else "1" * 64)}
            self.assertNotEqual(verification_binding(basis), verification_binding(wrong))

    def test_sealed_inventory_yields_exact_scoped_object_keys(self):
        captured = self.legacy("normal")
        for version in (1, 2):
            with self.subTest(version=version):
                root = self.work / f"bundle-{version}"
                with open_capture(*captured) as capture:
                    exact = sample_bundle(root, capture, version)
                    bundle = Bundle.load(root, capture, exact, FAMILIES)
                    incarnation = "00000000-0000-4000-8000-0000000000aa"
                    objects, links = expected_objects(bundle, incarnation)
                    self.assertEqual(len(objects), 5)
                    self.assertEqual(len(links), 3)
                    self.assertTrue(all(key.startswith("projects/fixture-project/tickets/fixture-task/") for key in links))
                    with self.assertRaises(Refusal):
                        Bundle.load(root, capture, HEX, FAMILIES)
