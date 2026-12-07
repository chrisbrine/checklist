"""L1 checks of source refusal and independent wire readers at the move bounds."""

from contextlib import closing
from decimal import Decimal
from io import BytesIO
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from capture import collation
from destination_limits import destination_types
from evidence import Directory, canonical, decode, Refusal, sha
from move_limits import LIMITS
from postgres import Postgres
from projection_frames import application_frames, staged_frame
from projections import Ledger
from rehearsal import preflight_source
from rendered_limits import JsonBody, rendered_json_size, text_copy
from s5_forward import write_operator
from source_frames import check_sealed_streams
from source_preflight import Refusals, scan_source
from streams import check_staged, command_projection, lines
from target_checks import SCHEMA_COLUMNS
from test_source_preflight import add_record, source_db
from verify import verify
import source_bundle


def review(checks):
    return {"id": "review", "project_id": "project", "revision": 1, "checks": checks,
            "actor": "reviewer", "task_id": "ticket", "review_request_id": "request",
            "gate": "review", "verdict": "pass", "manifest_id": "manifest",
            "created_at": "2026-12-01T20:00:00Z"}


def review_line(payload):
    return canonical({"key": [payload["id"]], "revision": 1, "source_ordinal": None, "disposition": "retained",
                      "source_epic_payload": "payload_too_large" if len(canonical(payload)) > 2_000_000 else "valid",
                      "body": {"project_id": payload["project_id"], "data": payload}}) + b"\n"


def make_bound_capture(root, *, record_fixture=None, metadata_fixture=None):
    revise_capture = source_bundle.revise_capture
    streams = source_bundle.streams

    def add_inputs(capture):
        manifest = revise_capture(capture)
        path = capture / "database.sqlite"
        with closing(sqlite3.connect(path)) as db:
            db.create_collation("checklist_storage_v2", collation)
            if record_fixture:
                family, payload = record_fixture
                db.execute("INSERT INTO records (id,type,project_id,revision,data) VALUES (?,?,?,?,?)",
                           (payload["id"], family, payload["project_id"], 1, canonical(payload).decode()))
                manifest["recordFamilies"][family] = 1
                manifest["tableRows"]["records"] += 1
            if metadata_fixture:
                db.execute("INSERT INTO metadata VALUES (?,?)", metadata_fixture)
                manifest["tableRows"]["metadata"] += 1
            db.commit()
        manifest.update(databaseSize=path.stat().st_size, databaseSHA256=sha(path.read_bytes()))
        (capture / "manifest.json").write_bytes(canonical(manifest))
        return manifest

    def fixture_streams(root, db):
        for family, file in streams(root, db):
            label = family["label"]
            if record_fixture and label == record_fixture[0]:
                payload = record_fixture[1]
                size = len(canonical(payload))
                entry = source_bundle.entry(payload["id"], {"data": payload, "project_id": payload["project_id"]},
                                            revision=1, epic="payload_too_large" if size > 2_000_000 else "valid")
                family, file = source_bundle.emit(root, "records", label, [entry])
            if metadata_fixture and label == metadata_fixture[0]:
                namespace = label.partition(":")[0]
                entry = source_bundle.entry(label, {"value": decode(metadata_fixture[1])})
                family, file = source_bundle.emit(root, "metadata", namespace, [entry])
                family["label"] = namespace + ":"
            yield family, file

    with patch.object(source_bundle, "revise_capture", add_inputs), patch.object(source_bundle, "streams", fixture_streams):
        return source_bundle.make(root)


def check_source_phases(profile):
    preflight_source({"root": profile["capture"], "database": "database.sqlite"})
    with Directory(profile["bundle"]) as directory:
        manifest, _ = directory.json("manifest.json", LIMITS["manifest_bytes"])
        check_sealed_streams(directory, manifest)


def review_projection(report, data):
    stub = SimpleNamespace(manifest={"managed_inventory": []})
    with closing(Ledger(":memory:", stub, refusals=report)) as ledger:
        ledger.record("review", decode(review_line(data)))
        ledger.complete()


class MoveSizeLimits(unittest.TestCase):
    def assert_frame_edge(self, table, project, size=None):
        measured = Refusals(measure=True)
        project(measured)
        self.assertEqual(measured.total, 0)
        if size is None:
            size = measured.frame_sizes[table]
        else:
            self.assertEqual(measured.frame_sizes[table], size)
        self.assertGreater(size, 0)
        reason = f"{table} PostgreSQL evidence frame"
        for cap, wanted in ((size, []), (size - 1, [size])):
            with self.subTest(table=table, cap=cap), patch.dict(LIMITS, verifier_row_bytes=cap):
                report = Refusals()
                project(report)
                self.assertEqual([entry["bytes"] for entry in report.entries if reason in entry["reason"]], wanted)

    def test_sealed_cleanup_reproducer_refuses_before_provisioning(self):
        raw = '{"limits":[' + ",".join(['{"maximum":1e-300}'] * 112_000) + "]}"
        with TemporaryDirectory() as work:
            profile = make_bound_capture(Path(work).resolve() / "fixture",
                                         metadata_fixture=("ticket-cleanup-planning:fixture-project", raw))
            check_source_phases(profile)
            with self.assertRaisesRegex(Refusal, r"project_cleanup_heads.*35504106"):
                verify(profile, source_only=True, preflight=True)

    def test_sealed_storage_summary_admits_native_jsonb_and_split_details(self):
        from test_verify import record

        summary = {"limits": [Decimal("1e-300")] * 100_000, "reason": '"' * 1_000_000}
        payload = record("storage_job", "fixture-job", {"kind": "cleanup", "state": "complete",
                                                        "objects": [], "summary": summary})["body"]["data"]
        with TemporaryDirectory() as work:
            profile = make_bound_capture(Path(work).resolve() / "fixture", record_fixture=("storage_job", payload))
            check_source_phases(profile)
            self.assertEqual(verify(profile, source_only=True, preflight=True)["status"], "source_verified")
            for cap in (32_400_826, 32_400_825):
                with self.subTest(cap=cap), patch.dict(LIMITS, verifier_row_bytes=cap):
                    if cap == 32_400_826:
                        self.assertEqual(verify(profile, source_only=True, preflight=True)["status"], "source_verified")
                    else:
                        with self.assertRaisesRegex(Refusal, r"storage_jobs.*32400826"):
                            verify(profile, source_only=True, preflight=True)

    def test_sql_numeric_scale_and_text_copy_match_the_rendered_bytes(self):
        value = {"λ\"\\": [Decimal("-1.2300e-2"), Decimal("0e-3"), Decimal("1200e+5"), "\n"]}
        sql = '{"λ\\"\\\\": [-0.012300, 0.000, 120000000, "\\n"]}'
        self.assertEqual(rendered_json_size(value), len(sql.encode()))
        self.assertEqual(rendered_json_size(text_copy(value)), len(canonical(sql)))

    def test_staged_envelope_charges_the_two_hex_strings_and_lf(self):
        line = {"key": ["λ"], "source_ordinal": "123"}
        sealed = b"{}\n"
        identity = canonical(["records", line["key"]]).hex()
        sql = f'[12, "{identity}", 123, "7b7d"]\n'.encode()
        for limit, total in ((len(sql), 0), (len(sql) - 1, 1)):
            with self.subTest(limit=limit), patch.dict(LIMITS, verifier_row_bytes=limit):
                report = Refusals()
                staged_frame(report, "records", "fixture", 12, line, len(sealed))
                self.assertEqual(report.total, total)
                if total:
                    self.assertEqual(report.entries[0]["bytes"], len(sql))

    def test_final_event_and_backup_history_use_fixed_point_size(self):
        stub = SimpleNamespace(manifest={"managed_inventory": [], "captured_at": "2026-12-01T00:00:00Z"})
        expansion = [Decimal("1e-300")] * 40

        def project(report):
            with closing(Ledger(":memory:", stub, refusals=report)) as ledger:
                ledger.event({"key": ["1", "event"], "disposition": "retained", "source_epic_payload": "valid",
                              "body": {"data": {"origin": "owner_verified", "limits": expansion},
                                       "occurred_at": "2026-12-01T00:00:00Z", "kind": "task_archive",
                                       "project_id": "project", "actor": "owner", "entity_id": "ticket"}})
                ledger.metadata("backup-generation:", source_bundle.entry("backup-generation:backup", {"value": {
                    "operation_id": "backup", "observations": expansion,
                }}))
                ledger.complete()

        row = {"seq": 1, "id": "event", "occurred_at": "2026-12-01T00:00:00+00:00",
               "project_id": "project", "actor": "owner", "entity_id": "ticket", "kind": "task_archive",
               "owner_proof_id": None, "entity_kind": None, "entity_revision": None,
               "payload": {"origin": "legacy_human", "limits": ["point"] * 40},
               "visibility": "owner", "visibility_key": None}
        base = len(json.dumps(row).replace('"point"', "0." + "0" * 299 + "1"))
        self.assert_frame_edge("events", project, base + len(f', "_epic_bytes": {base}') + 1)
        self.assert_frame_edge("backup_generations", project)

    def test_typed_request_frame_combines_form_and_details(self):
        stub = SimpleNamespace(manifest={"managed_inventory": []})
        form = {"questions": [Decimal("1e-300")] * 21}

        def project(report):
            with closing(Ledger(":memory:", stub, refusals=report)) as ledger:
                ledger.row("human_requests", "request", {
                    "project_id": "project", "id": "request", "form": form, "_body": JsonBody({"form": form}),
                })

        self.assert_frame_edge("human_requests", project)
        report = Refusals()
        with patch.dict(LIMITS, verifier_row_bytes=10_000):
            project(report)
        entry, = report.entries
        self.assertIn("human_requests", entry["reason"])
        self.assertLess(rendered_json_size(form), 10_000)
        self.assertGreater(entry["bytes"], 2 * rendered_json_size(form))

    def test_cleanup_head_combines_individually_admissible_fields(self):
        from test_verify import record

        stub = SimpleNamespace(manifest={"managed_inventory": []})
        planning = {"limits": [{"maximum": Decimal("1e-300")}] * 16}
        passes = [{"bytes": Decimal("1e-300")}] * 16
        row = {"project_id": "project", "first_receipt_id": None, "planning": planning, "pass_results": passes}
        size = rendered_json_size(row) + 1
        for limit, total in ((size, 0), (size - 1, 1)):
            with self.subTest(limit=limit), patch.dict(LIMITS, verifier_row_bytes=limit):
                report = Refusals()
                with closing(Ledger(":memory:", stub, refusals=report)) as ledger:
                    ledger.expect("records", "project", record("project", "project", {"name": "Project"}))
                    for label, value in (("ticket-cleanup-planning:", planning), ("ticket-cleanup-pass-results:", passes)):
                        ledger.metadata(label, source_bundle.entry(label + "project", {"value": value}))
                    ledger.complete()
                cleanup = [entry for entry in report.entries if entry["kind"] == "project_cleanup"]
                self.assertEqual(len(cleanup), total)
                if cleanup:
                    self.assertEqual(cleanup[0]["bytes"], size)
        self.assertLess(max(map(rendered_json_size, (planning, passes))), size - 1)

    def test_storage_job_charges_its_inline_details_and_summary(self):
        from test_verify import record

        stub = SimpleNamespace(manifest={"managed_inventory": []})
        report = Refusals()
        summary = {"observations": [Decimal("1e-300")] * 21}
        with closing(Ledger(":memory:", stub, refusals=report)) as ledger, \
                patch.dict(LIMITS, verifier_row_bytes=10_000):
            ledger.record("storage_job", record("storage_job", "job", {
                "kind": "cleanup", "state": "complete", "objects": [], "summary": summary,
            }))
            ledger.complete()
        entry, = report.entries
        self.assertIn("storage_jobs PostgreSQL evidence frame", entry["reason"])
        self.assertLess(rendered_json_size(summary), 10_000)
        self.assertGreater(entry["bytes"], 2 * rendered_json_size(summary))

    def test_storage_job_defaults_only_a_null_summary(self):
        from test_verify import record

        stub = SimpleNamespace(manifest={"managed_inventory": []})
        for job in ({"kind": "cleanup"}, {"kind": "cleanup", "cause": "media_round_delete",
                                         "round_id": "round", "deletion": {}}):
            for summary in (None, [], "", 0, False):
                with self.subTest(job=job, summary=summary), closing(Ledger(":memory:", stub)) as ledger:
                    ledger.record("storage_job", record("storage_job", "job", job | {
                        "objects": [], "state": "complete", "summary": summary,
                    }))
                    ledger.complete()
                    self.assertEqual(canonical(ledger.expected_row("storage_jobs", "job")["summary"]),
                                     canonical({} if summary is None else summary))

    def test_epic_readback_charges_the_assembled_payload_hex(self):
        stub = SimpleNamespace(manifest={"managed_inventory": []})
        data = {"name": "x" * 1000}

        def project(report):
            with closing(Ledger(":memory:", stub, refusals=report)) as ledger, \
                    patch.dict(LIMITS, inline_payload_bytes=64, payload_part_bytes=100):
                ledger.row("workflow_records", "metadata", {
                    "id": "receipt", "family": "legacy_restore", "project_id": None, "revision": 1,
                    "state": "historical", "_body": JsonBody(data),
                })

        self.assert_frame_edge("workflow_records", project)
        part = f'["{"0" * 36}", 1011, 11, "{"0" * 64}", 9, "{"0" * 200}"]\n'
        self.assert_frame_edge("payload_parts", project, len(part))
        report = Refusals()
        with patch.dict(LIMITS, verifier_row_bytes=1800):
            project(report)
        entry, = report.entries
        self.assertIn("workflow_records PostgreSQL evidence frame", entry["reason"])
        self.assertGreater(entry["bytes"], 2 * len(canonical(data)))
        self.assertLess(entry["bytes"], 2 * len(canonical(data)) + 500)

    def test_command_frame_measures_inline_and_split_replay(self):
        stub = SimpleNamespace(manifest={"managed_inventory": [], "source_incarnation": "source"})
        report = Refusals()
        result = {"data": [Decimal("1e-300")] * 40}
        command = {"key": ["owner", "00000000-0000-4000-8000-000000000000"], "disposition": "retained",
                   "body": {"legacy_digest": "0" * 64, "result": result}}

        def project(report):
            with closing(Ledger(":memory:", stub, refusals=report)) as ledger:
                ledger.command(command)
                ledger.complete()

        self.assert_frame_edge("commands", project)
        with closing(Ledger(":memory:", stub, refusals=report)) as ledger, \
                patch.dict(LIMITS, verifier_row_bytes=10_000):
            ledger.command(command)
            ledger.complete()
            entry, = report.entries
            self.assertIn("commands PostgreSQL evidence frame", entry["reason"])
        report = Refusals()
        with closing(Ledger(":memory:", stub, refusals=report)) as ledger, \
                patch.dict(LIMITS, inline_payload_bytes=64, payload_part_bytes=150, verifier_row_bytes=385):
            ledger.command(command)
            parent = ledger.pop_command(*command["key"])
            ledger.row("commands", "operations", parent)
            ledger.complete()
        self.assertEqual({entry["kind"] for entry in report.entries}, {"operations"})
        self.assertTrue(any("payload_parts PostgreSQL evidence frame" in entry["reason"] for entry in report.entries))
        self.assertTrue(all(entry["bytes"] < rendered_json_size(result) for entry in report.entries))

    def test_replaced_command_is_admitted_using_only_the_final_frame(self):
        ident = "00000000-0000-4000-8000-000000000000"
        stub = SimpleNamespace(manifest={"managed_inventory": [], "source_incarnation": "source"})
        command = {"key": ["owner", ident], "disposition": "retained", "body": {
            "legacy_digest": "0" * 64, "result": {"method": "x" * 1000, "data": {"state": "complete"}},
        }}

        def project(report):
            with closing(Ledger(":memory:", stub, refusals=report)) as ledger:
                ledger.command(command)
                parent = ledger.pop_command(*command["key"])
                ledger.row("commands", "commands", parent | {"method": "backup_create"})
                ledger.complete()

        self.assert_frame_edge("commands", project)

    def test_received_and_deletion_view_measure_copied_values(self):
        stub = SimpleNamespace(manifest={"managed_inventory": []})
        recipient = "λ" * 2600
        member = {"id": [Decimal("1e-300")] * 20, "family": [Decimal("1e-300")] * 20}

        def project(report):
            with closing(Ledger(":memory:", stub, refusals=report)) as ledger:
                ledger.row("messages", "message", {"project_id": "project", "id": "message",
                    "_body": JsonBody({"delivery_omissions": [{"recipient_session_id": recipient,
                                                              "state": "not_delivered_binding_stale"}]})})
                ledger.row("storage_job_items", "storage_job",
                           {"job_id": "job", "section": "delete_records", "ordinal": 0, "_body": JsonBody(member)})

        self.assert_frame_edge("agents_received_rows", project)
        self.assert_frame_edge("media_deletion_journal_members", project)
        report = Refusals()
        with patch.dict(LIMITS, verifier_row_bytes=10_000):
            project(report)
        reasons = {entry["reason"].split()[0] for entry in report.entries}
        self.assertTrue({"agents_received_rows", "media_deletion_journal_members"} <= reasons)

    def test_application_join_budgets_source_values_from_multiple_rows(self):
        stub = SimpleNamespace(manifest={"managed_inventory": []})

        def project(report):
            with closing(Ledger(":memory:", stub, refusals=report)) as ledger:
                # SQLite normalizes Decimal values. The SQL text cast keeps their display scale.
                expansion = [Decimal("0e-300")] * 17
                ledger.row("projects", "project", {"id": "project", "name": expansion, "_body": JsonBody({})})
                ledger.row("tickets", "task", {"project_id": "project", "id": "ticket", "key": expansion,
                                                "_body": JsonBody({})})
                ledger.row("human_requests", "request", {"project_id": "project", "id": "request", "task_id": "ticket",
                                                         "state": "open", "storage_order": 1, "form": {},
                                                         "_body": JsonBody({})})
                application_frames(report, ledger.db)

        cast = "[" + ", ".join(["0." + "0" * 300] * 17) + "]"
        size = len(f'["project", "request", "{cast}", "{cast}"]' + "\n")
        self.assert_frame_edge("overview_requests", project, size)

    def test_repeated_sql_limits_match_the_move_table(self):
        migrations = Path(__file__).resolve().parents[3] / "checklist-store-core/migrations"
        baseline = (migrations / "020000_baseline.sql").read_text()
        stage = (migrations / "070200_import.sql").read_text()
        self.assertIn(f"octet_length(VALUE) BETWEEN 1 AND {LIMITS['entity_id_bytes']}", baseline)
        self.assertIn(f"bytes <= {LIMITS['logical_payload_bytes']}", baseline)
        self.assertIn(f"octet_length(data) <= {LIMITS['payload_part_bytes']}", baseline)
        self.assertIn(f"octet_length(line) BETWEEN 2 AND {LIMITS['sealed_line_bytes']}", stage)

    def test_inventory_tracks_json_columns_in_every_verified_table(self):
        migrations = Path(__file__).resolve().parents[3] / "checklist-store-core/migrations"
        json_type = r"(?:checklist\.)?(?:small_json|jsonb)\b"
        actual = set()
        for path in migrations.glob("*.sql"):
            sql = path.read_text()
            for table, body in re.findall(r"CREATE TABLE (?:checklist\.)?(\w+)\s*\((.*?)\);", sql, re.S):
                columns = re.findall(r"(?:^|,)\s*(\w+)\s+" + json_type, body)
                actual.update((table, column) for column in columns if table in SCHEMA_COLUMNS)
            for table, body in re.findall(r"ALTER TABLE (?:checklist\.)?(\w+)\s+(.*?);", sql, re.S):
                columns = re.findall(r"ADD COLUMN\s+(\w+)\s+" + json_type, body)
                actual.update((table, column) for column in columns if table in SCHEMA_COLUMNS)
        expected = {(table, column) for table, columns in destination_types().items() if table in SCHEMA_COLUMNS
                    for column, kind in columns.items() if kind in {"jsonb", "small_json"}}
        self.assertEqual(actual, expected)

    def test_s5_source_fixture_holds_all_three_accepted_edges(self):
        generator = Path(__file__).resolve().parents[1] / "7Ab/make_projection.py"
        with TemporaryDirectory() as work:
            root = Path(work) / "fixture"
            subprocess.run([sys.executable, "-B", generator, root, "exportable-move-bounds"],
                           check=True, timeout=30)
            path = root / "capture/database.sqlite"
            with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
                db.create_collation("checklist_storage_v2", collation)
                scan_source(db).finish()
                raw, = db.execute("SELECT data FROM records WHERE id='fictional-rendered-limit'").fetchone()
                payload = decode(raw)
                report = Refusals(measure=True)
                review_projection(report, payload)
                self.assertEqual(report.frame_sizes["reviews"], LIMITS["verifier_row_bytes"] - 1)
                raw, = db.execute("SELECT data FROM records WHERE id='fictional-sealed-limit'").fetchone()
                payload = decode(raw)
                wire = {"key": [payload["id"]], "revision": 1, "source_ordinal": None,
                        "disposition": "retained", "source_epic_payload": "payload_too_large",
                        "body": {"project_id": payload["project_id"], "data": payload}}
                self.assertEqual(len(canonical(wire)) + 1, LIMITS["sealed_line_bytes"] - 1)
                longest, = db.execute("SELECT max(length(CAST(id AS BLOB))) FROM records WHERE type='session'").fetchone()
                self.assertEqual(longest, LIMITS["entity_id_bytes"] - 1)
            destination = dict(server="fixture", incarnation="fixture", build="0" * 64,
                               endpoint="http://127.0.0.1:1234", region="us-east-1", bucket="fixture")
            with patch.dict(os.environ, CHECKLIST_3I_S3_ACCESS_FILE="fixture-access",
                            CHECKLIST_3I_S3_SECRET_FILE="fixture-secret"):
                write_operator(Path(work).resolve(), destination, "verifier", "owner", "recovery")
            budget = decode((Path(work) / "operator.json").read_bytes())["staging_budget_bytes"]
            # Count the first pass's staged and projected copies of just the near-limit line.
            self.assertGreater(budget, 12 * (LIMITS["sealed_line_bytes"] - 1))

    def test_reported_postgres_expansion_refuses_with_source_identity(self):
        raw = b'{"checks":[[' + b"1e-300," * 111_999 + b"1e-300]]}"
        with closing(source_db()) as db:
            add_record(db, "review", "review", raw)
            scan_source(db).finish()
        report = Refusals()
        review_projection(report, review(decode(raw)["checks"]))
        entry, = report.entries
        self.assertEqual(report.total, 1)
        self.assertEqual(entry["id"], ["project", "review"])
        self.assertEqual(entry["path"], "/data")
        self.assertGreater(entry["bytes"], LIMITS["verifier_row_bytes"])
        self.assertLess(len(raw), LIMITS["sealed_line_bytes"])

    def test_reported_review_frame_refuses_with_live_or_tombstoned_command(self):
        limit = LIMITS["sealed_line_bytes"]
        for result in ('{"pruned":true}', '{"data":{"checks":[{"bytes":1.25,"result":"pass"}]}}'):
            with self.subTest(tombstoned="pruned" in result), closing(source_db()) as db:
                add_record(db, "review", "review", review(["x" * limit]))
                db.execute("INSERT INTO commands VALUES (?,?,?,?)", ("principal", "command", "digest", result))
                report = scan_source(db)
                entry, = report.entries
                self.assertEqual((report.total, entry["id"], entry["path"]), (1, ["review"], "/frame"))
                self.assertGreater(entry["bytes"], limit)

    def test_sealed_frame_bytes_include_envelope_escapes_and_newline(self):
        for token in ("x", 'λ"\\\t'):
            small = token != "x"
            limit = len(review_line(review([token]))) + 1 if small else LIMITS["sealed_line_bytes"]
            overhead = len(review_line(review(["x" * 2_000_001]))) - 2_000_001
            accepted = token if small else token * (limit - overhead - 1)
            for delta in (0, 1, 2):
                payload = review([accepted + "x" * delta])
                frame = review_line(payload)
                with self.subTest(token=token, delta=delta), closing(source_db()) as db:
                    with patch.dict(LIMITS, sealed_line_bytes=limit):
                        add_record(db, "review", "review", payload)
                        report = scan_source(db)
                        if delta < 2:
                            report.finish()
                            self.assertEqual(len(frame), limit - 1 + delta)
                            self.assertEqual(list(lines(BytesIO(frame))), [frame])
                        else:
                            self.assertEqual(report.entries[0]["bytes"], len(frame))
                            with self.assertRaises(Refusal):
                                list(lines(BytesIO(frame)))

    def test_fixed_point_read_one_byte_under_limit_and_reject_next_over(self):
        limit = LIMITS["verifier_row_bytes"]
        checks = [[Decimal("1e-300")] * 110_000, ""]
        payload = review(checks)
        measured = Refusals(measure=True)
        review_projection(measured, payload)
        baseline = measured.frame_sizes["reviews"]
        checks[1] = "λ" * ((limit - baseline - 1) // 2) + "x" * ((limit - baseline - 1) % 2)
        for suffix in ("", "x", "xx"):
            data = review([[*checks[0]], checks[1] + suffix])
            report = Refusals()
            review_projection(report, data)
            body = '["' + "x" * (limit - 6 + len(suffix)) + '"]\n'
            self.assertEqual(len(body), limit - 1 + len(suffix))
            postgres = Postgres(SimpleNamespace(stdout=BytesIO(body.encode() + b"move_verify_end_1\n")))
            with patch.object(postgres, "send"):
                if len(suffix) < 2:
                    report.finish()
                    self.assertEqual(len(list(postgres.rows("SELECT 1"))), 1)
                else:
                    self.assertEqual(report.entries[0]["bytes"], limit + 1)
                    with self.assertRaisesRegex(Refusal, "PostgreSQL evidence frame"):
                        list(postgres.rows("SELECT 1"))

    def test_identity_one_byte_under_limit_moves_without_normalization(self):
        for value, accepted in (("s" * 511, True), ("λ" * 255 + "x", True),
                                ("λ" * 256, True), ("s" * 513, False), ("λ" * 256 + "x", False)):
            with self.subTest(size=len(value.encode())), closing(source_db()) as db:
                add_record(db, "session", value, {"id": value})
                report = scan_source(db)
                if accepted:
                    report.finish()
                    frame = canonical({"key": [value]}) + b"\n"
                    identity = canonical(["records", [value]]).hex()
                    check_staged([1, identity, None, frame[:-1].hex()], frame,
                                 {"key": [value], "source_ordinal": None}, "records", 1)
                else:
                    entry, = report.entries
                    self.assertEqual((entry["reason"], entry["id"]),
                                     ("sessions.id outside entity_id (1–512 bytes)", [value]))

    def test_generated_frames_and_staged_identity_use_independent_byte_budgets(self):
        manifest = {"families": [{"path": "records/events--events.ndjson", "label": "events"}]}
        with patch.dict(LIMITS, sealed_line_bytes=128):
            directory = SimpleNamespace(regular=lambda _path: BytesIO(b"x" * 128 + b"\n" + b"x" * 350 + b"\n"))
            with self.assertRaisesRegex(Refusal, '"total":2.*"bytes":129.*"bytes":351'):
                check_sealed_streams(directory, manifest)
        key = "key-" + "\x01" * 500
        with closing(source_db()) as db:
            add_record(db, "session", key, {"id": key})
            entry, = scan_source(db).entries
        self.assertEqual(entry["path"], "/key")
        self.assertGreater(entry["bytes"], LIMITS["staged_identity_bytes"])

    def test_source_and_stage_charge_the_sealed_body_nesting(self):
        bound = LIMITS["json_nesting"]
        for arrays, refusal in ((bound - 3, None), (bound - 2, "sealed JSON"), (bound - 1, "source JSON")):
            raw = b'{"checks":' + b"[" * arrays + b"null" + b"]" * arrays + b"}"
            with self.subTest(arrays=arrays), closing(source_db()) as db:
                add_record(db, "review", "review", raw)
                report = scan_source(db)
            if refusal is None:
                report.finish()
            else:
                entry, = report.entries
                self.assertTrue(entry["reason"].startswith(refusal))

    def test_generated_backup_receipt_is_screened_at_the_sealed_body_depth(self):
        bound = LIMITS["json_nesting"]
        manifest = {"families": [{"path": "records/metadata--command-operation.ndjson",
                                  "label": "command-operation:"}]}
        for depth, accepted in ((bound - 3, True), (bound - 2, False)):
            receipt = b"[" * depth + b"null" + b"]" * depth
            frame = b'{"body":{"backup_commit_proof":{"receipt":' + receipt + b"}}}\n"
            directory = SimpleNamespace(regular=lambda _path: BytesIO(frame))
            if accepted:
                check_sealed_streams(directory, manifest)
            else:
                with self.assertRaisesRegex(Refusal, "sealed JSON exceeds nesting bound"):
                    check_sealed_streams(directory, manifest)

    def test_independent_receipt_projection_keeps_numeric_checks_inline_and_split(self):
        checks = [{"result": "pass", "bytes": Decimal("1.25")}, {"bytes": "private"}, {"bytes": [1]}]
        for length in (0, LIMITS["inline_payload_bytes"]):
            original = {"data": {"checks": checks, "reason": "x" * length}}
            disposition, _, result = command_projection(original)
            self.assertEqual(disposition, "redacted")
            self.assertEqual(result["data"]["checks"], [checks[0], {}, {}])
            self.assertEqual(len(canonical(result)) > LIMITS["inline_payload_bytes"], length > 0)
