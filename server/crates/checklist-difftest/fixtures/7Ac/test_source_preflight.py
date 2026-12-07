"""The read-only move projection refuses loss before creating a destination."""

from contextlib import closing
from decimal import Decimal
import hashlib
import json
import sqlite3
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from destination_limits import (INTEGERS, destination_types, managed_refusals, object_key,
                                pg_scalar, rendered_json_size)
from evidence import Refusal, canonical, decode, exact, record_line
from source_preflight import RecordCheck, Refusals, scan_source
from record_contract import legacy_expiry
from move_limits import LIMITS
from streams import Streams, check_staged
from verify import finish, source_diagnostics


def source_db():
    db = sqlite3.connect(":memory:")
    db.executescript("""
        CREATE TABLE metadata (key TEXT PRIMARY KEY, value TEXT);
        CREATE TABLE records (id TEXT PRIMARY KEY, type TEXT, project_id TEXT, revision INTEGER, data TEXT);
        CREATE TABLE events (seq INTEGER PRIMARY KEY, id TEXT, project_id TEXT, entity_id TEXT,
                             actor TEXT, kind TEXT, occurred_at TEXT, data TEXT);
        CREATE TABLE commands (principal TEXT, command_id TEXT, digest TEXT, result TEXT);
    """)
    return db


def add_record(db, family, ident, data):
    raw = data if isinstance(data, (bytes, str)) else canonical(data).decode()
    db.execute("INSERT INTO records VALUES (?,?,?,?,?)", (ident, family, "project", 1, raw))


def report_payload(error):
    return json.loads(str(error).split(": ", 1)[1])


class SourcePreflight(unittest.TestCase):
    def report_for(self, db):
        with self.assertRaises(Refusal) as raised:
            scan_source(db).finish()
        return report_payload(raised.exception)

    def test_rich_note_preserves_source_body_fallback_and_content_digest(self):
        fallback = "A\0B"
        content = {"schema_version": 1,
                   "blocks": [{"block_id": "body", "type": "markdown", "fallback": fallback}]}
        digest = hashlib.sha256(canonical({"text": fallback, "content": content})).hexdigest()
        data = {"id": "rich", "project_id": "project", "revision": 1, "body": fallback,
                "content": content, "content_schema_version": 1, "content_digest": digest}
        with closing(source_db()) as db:
            add_record(db, "message", "rich", data)
            before = db.execute("SELECT data FROM records").fetchone()[0]
            report = self.report_for(db)
            self.assertEqual(before, db.execute("SELECT data FROM records").fetchone()[0])
        self.assertEqual(report["total"], 2)
        self.assertEqual({entry["path"] for entry in report["entries"]},
                         {"/data/body", "/data/content/blocks/0/fallback"})
        self.assertTrue(all(item["kind"] == "message" and item["id"] == ["rich"] and item["bytes"] == 3
                            for item in report["entries"]))

    def test_swift_sized_notes_and_review_exceed_the_former_json_limit(self):
        body = "A" + "\x01" * 50_000
        self.assertLess(len(body.encode()), 65_536)
        checks = [{"reason": "x" * 3_000, "result": "pass"}] * 100
        with closing(source_db()) as db:
            add_record(db, "message", "ordinary", {"body": body})
            add_record(db, "review", "review", {"checks": checks})
            scan_source(db).finish()
        self.assertGreater(rendered_json_size({"body": body}), 262_144)
        self.assertGreater(rendered_json_size({"checks": checks}), 262_144)

    def test_surrogate_media_column_key_is_refused_before_encoding(self):
        data = r'{"id":"media","project_id":"project","revision":1,"columns":{"col\ud800":"x"}}'
        with closing(source_db()) as db:
            add_record(db, "media_intake_row", "media", data)
            bundle = SimpleNamespace(manifest={"source_incarnation": "source"})
            line = {"key": ["media"], "revision": 1, "disposition": "retained", "source_ordinal": None,
                    "body": {"project_id": "project", "data": {}}, "source_epic_payload": "valid"}
            with self.assertRaises(Refusal) as raised, source_diagnostics(db):
                Streams(bundle, db).line({"table": "records", "label": "media_intake_row"},
                                         canonical(line) + b"\n", None, hashlib.sha256())
            entry, = report_payload(raised.exception)["entries"]
            self.assertEqual(entry, self.report_for(db)["entries"][0])
        self.assertEqual((entry["member"], entry["path"], entry["reason"], entry["bytes"]),
                         (True, "/data/columns/col\ud800", "unpaired surrogate", 9))

    def test_refusal_caps_entries_and_counts_every_violation(self):
        with closing(source_db()) as db:
            for index in range(1050):
                add_record(db, "message", f"r{index}", {"body": "A\0B"})
            report = self.report_for(db)
        self.assertEqual(report["total"], 1050)
        self.assertEqual(len(report["entries"]), 1000)
        self.assertEqual(report["entries"][-1]["id"], ["r999"])

    def test_sqlite_cells_cover_records_events_commands_metadata_and_managed_refs(self):
        with closing(source_db()) as db:
            add_record(db, "attachment", "attach\0", br'{"task_id":"t\udc00","name":"\u0000"}')
            add_record(db, "message", "invalid", b'{"body":"\xff"}')
            db.execute("INSERT INTO metadata VALUES (?,?)", ("ticket-cleanup-first:proj", "job\0"))
            db.execute("INSERT INTO metadata VALUES (?,?)", ("cursor_seal_key", b'\xff'))
            db.execute("INSERT INTO commands VALUES (?,?,?,?)",
                       ("principal", "command", "digest", br'{"data":{"reason":1e131072}}'))
            db.execute("INSERT INTO events VALUES (?,?,?,?,?,?,?,?)",
                       (1, "event", None, None, "A\0B", "task_archive", "time", b'{"reason":"\0"}'))
            report = self.report_for(db)
        observed = {(row["kind"], row["path"], row["reason"]) for row in report["entries"]}
        self.assertEqual(observed, {
            ("attachment", "/id", "U+0000"),
            ("attachment", "/data/task_id", "unpaired surrogate"),
            ("attachment", "/data/name", "U+0000"),
            ("message", "/data", "invalid UTF-8"),
            ("metadata", "/value", "U+0000"),
            ("commands", "/result/data/reason", "number outside PostgreSQL numeric"),
            ("events", "/actor", "U+0000"),
            ("events", "/data", "U+0000"),
        })

    def test_valid_pairs_literal_escapes_and_valid_staged_bytes_remain_exact(self):
        raw = r'{"id":"message","body":"\ud800\udc00 \\ud800 \\u0000","revision":1,"project_id":"project"}'
        row = decode(raw)
        line = {"key": ["message"], "body": {"project_id": "project", "data": row},
                "disposition": "retained", "revision": 1, "source_ordinal": "1", "source_epic_payload": "valid"}
        data = canonical(line) + b"\n"
        with closing(source_db()) as source:
            add_record(source, "message", "message", raw)
            scan_source(source).finish()
            bundle = SimpleNamespace(manifest={"source_incarnation": "source"})
            parsed, _ = Streams(bundle, source).line({"table": "records", "label": "message"},
                                                    data, None, hashlib.sha256())
        self.assertEqual(parsed, line)
        identity = canonical(["records", ["message"]]).hex()
        check_staged([1, identity, 1, data[:-1].hex()], data, parsed, "records", 1)
        with self.assertRaisesRegex(Refusal, "staged bytes"):
            check_staged([1, identity, 1, canonical(row).hex()], data, parsed, "records", 1)

    def test_postgres_numeric_boundaries_accept_all_representable_decimals(self):
        with closing(source_db()) as db:
            add_record(db, "review", "review",
                       b'{"measures":[1e131072,1e-16384,0e1073741824,1.234567890123456889,1e131071,1e-16383,0e131072]}')
            entries = self.report_for(db)["entries"]
        self.assertEqual([row["path"] for row in entries],
                         ["/data/measures/0", "/data/measures/1", "/data/measures/2"])
        self.assertTrue(all(row["reason"] == "number outside PostgreSQL numeric" for row in entries))

    def test_decimal_wire_checks_spelling_and_compares_exact_values(self):
        wire = b'{"expires_at":1796155200.1234566,"metadata":[1.2345678901234568,1.2300E2,-0,18446744073709551616]}\n'
        number_values = record_line(wire)
        self.assertEqual(legacy_expiry(number_values["expires_at"]), "2026-12-01T20:00:00.123457+00:00")
        self.assertTrue(exact(number_values, decode(b'{"expires_at":1796155200.123456600,"metadata":[1.2345678901234568,123,0,18446744073709551616]}')))
        self.assertFalse(exact(number_values["metadata"][0], Decimal("1.234567890123457")))
        with self.assertRaisesRegex(Refusal, "noncanonical export line"):
            record_line(wire.replace(b'{"expires_at"', b'{ "expires_at"'))

    def test_invalid_utf8_in_identity_columns_is_reported_without_raising(self):
        with closing(source_db()) as db:
            add_record(db, b"\xff", b"\xf0", {})
            db.execute("INSERT INTO metadata VALUES (CAST(? AS TEXT),?)", (b"\x80", "{}"))
            entries = self.report_for(db)["entries"]
        self.assertEqual([(item["kind"], item["id"], item["path"]) for item in entries], [
            ("records", [{"utf8_hex": "f0"}], "/type"),
            ("records", [{"utf8_hex": "f0"}], "/id"),
            ("metadata", [{"utf8_hex": "80"}], "/key"),
        ])

    def test_membership_and_session_allow_large_assembled_details(self):
        interval = {"id": "joined", "reason": "a" * 135_000}
        exit_row = {"id": "left", "membership_id": "joined", "reason": "b" * 135_000}
        self.assertGreater(rendered_json_size({"interval": interval, "exit": exit_row}), 262_144)
        with closing(source_db()) as db:
            add_record(db, "triage_membership_interval", "joined", interval)
            add_record(db, "triage_membership_exit", "left", exit_row)
            add_record(db, "session", "session", {"reason": "x" * 270_000})
            scan_source(db).finish()

    def test_backup_settings_and_history_are_sized_as_one_destination_payload(self):
        pins = [{"manifest_sha256": "f" * 64}] * 12
        prior = [{"manifest_sha256": "f" * 64, "source_fingerprint": "a" * 64}] * 13
        cap = 2400
        self.assertLess(len(canonical({"pins": pins})), cap)
        self.assertLess(len(canonical(prior)), cap)
        with closing(source_db()) as db, patch.dict(LIMITS, logical_payload_bytes=cap):
            db.executemany("INSERT INTO metadata VALUES (?,?)",
                           (("backup-retention-settings", canonical({"pins": pins}).decode()),
                            ("backup-protected-history", canonical(prior).decode())))
            entry, = self.report_for(db)["entries"]
        self.assertEqual((entry["kind"], entry["path"]), ("metadata", "/value/backup_history"))
        self.assertIn("workflow_records.details logical payload", entry["reason"])
        self.assertGreater(entry["bytes"], cap)

    def test_deletion_pages_are_sized_as_one_reconstructed_command_result(self):
        descriptor = {"relative_path": "objects/sample", "reason": "a" * 350}
        cap = 2100
        with closing(source_db()) as db, patch.dict(LIMITS, logical_payload_bytes=cap):
            add_record(db, "storage_job", "deletion", {"cause": "media_round_delete",
                       "parent_principal": "worker", "parent_command_id": "command",
                       "descriptor_page_generation": "generation", "deletion": {"round_id": "round"}})
            for index in range(2):
                add_record(db, "storage_job", f"page-{index}", {"cause": "descriptor_page",
                           "page_parent": "deletion", "media_initial_files": [descriptor] * 3})
            db.execute("INSERT INTO commands VALUES (?,?,?,?)", ("worker", "command", "digest",
                       canonical({"data": {"_media_deletion_receipt": "deletion"}}).decode()))
            entry, = self.report_for(db)["entries"]
        self.assertEqual((entry["id"], entry["path"]), (["worker", "command"], "/result/deletion"))
        self.assertIn("commands.result logical payload", entry["reason"])
        self.assertGreater(entry["bytes"], cap)

    def test_scoped_managed_key_is_bounded_as_one_destination_column(self):
        source = {"family": "attachment", "representation": "original", "source_ref": "managed",
                  "project_id": "λ" * 256, "ticket_id": "λ" * 256}
        manifest = {"managed_inventory": [{"state": "captured", "source": source}]}
        report = managed_refusals(manifest["managed_inventory"])
        key = object_key(source["project_id"], source["ticket_id"], "attachment", "0" * 36, "original")
        self.assertEqual([(row["id"], row["path"], row["bytes"]) for row in report.entries],
                         [(["managed"], "/source/object_key", len(key.encode()))])
        managed_refusals(manifest["managed_inventory"], {("attachment", "managed", "original")}).finish()

    def test_declared_sql_integer_limits_apply_at_the_original_field(self):
        with closing(source_db()) as db:
            add_record(db, "project", "project", {"ticket_cleanup": {"closed_days": 2**31}})
            add_record(db, "task", "task", {"sort_order": 2**63})
            entries = self.report_for(db)["entries"]
        self.assertEqual([(row["id"], row["path"]) for row in entries],
                         [(["project"], "/data/ticket_cleanup/closed_days"), (["task"], "/data/sort_order")])

    def test_postgresql_rendering_counts_separators_controls_utf8_and_numeric_exponents(self):
        value = {"a": ["\x01", "\t", "λ", Decimal("1e+20")], "b": False}
        postgres = '{"a": ["\\u0001", "\\t", "λ", 100000000000000000000], "b": false}'
        self.assertEqual(rendered_json_size(value), len(postgres.encode()))

    def test_column_and_domain_limits_at_the_boundary_for_all_inventory_members(self):
        for table, columns in destination_types().items():
            for column, typ in columns.items():
                with self.subTest(table=table, column=column, postgres_type=typ):
                    report = Refusals()
                    check = RecordCheck(report, "fixture", ("record",))
                    path = (column,)
                    if typ == "entity_id":
                        pg_scalar(check, table, column, "λ" * 256, path)
                        pg_scalar(check, table, column, "λ" * 257, path)
                    elif typ in INTEGERS:
                        _, high = INTEGERS[typ]
                        if (table, column) == ("projects", "closed_days"):
                            high = 36_500
                        pg_scalar(check, table, column, str(high), path)
                        pg_scalar(check, table, column, str(high + 1), path)
                    else:
                        continue
                    self.assertEqual(report.total, 1)

    def test_promotion_signs_the_exact_graph_without_replacement_data(self):
        digest = "ab" * 32
        bundle = SimpleNamespace(manifest={"source_snapshot_id": digest}, manifest_sha=digest,
                                 capture=SimpleNamespace(fence_sha=digest))
        target = {"journal": {"namespace_sha256": digest, "source_incarnation": "source", "source_fence": "fence"},
                  "objects": {}}
        destination = {"server": "server", "incarnation": "incarnation", "build": digest, "bucket": "bucket"}
        with patch("verify.sign_p256", return_value=b"signature") as sign:
            proof = finish({"destination": destination, "verifier_key": "fixture"}, bundle, {},
                           target, {"binding": digest})["promotion_proof"]
        self.assertNotIn("text_replacements", proof["statement"])
        self.assertEqual(decode(sign.call_args.args[1])[2], proof["statement"])
