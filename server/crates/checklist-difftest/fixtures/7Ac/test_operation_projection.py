"""Exercise the status and proof rules for legacy operation receipts."""

from contextlib import closing
from hashlib import sha256
from pathlib import Path
from types import SimpleNamespace
import unittest

from evidence import Refusal, canonical, decode
from operation_projection import error_digest, operation_id, source_operation_evidence
from projections import Ledger
from source_preflight import Refusals, scan_source
from streams import Streams, command_projection
from test_source_preflight import source_db


RECORDS = Path(__file__).resolve().parent / "retired-attachment-read" / "records"
EXPIRED_READ = {"attachment_read_expired": True, "data": {"id": "fictional-attachment"}}


def fixture():
    command = decode((RECORDS / "commands--tombstoned.ndjson").read_bytes())
    operation = decode((RECORDS / "metadata--command-operation.ndjson").read_bytes())
    return command, operation


def project(command, operation, original=EXPIRED_READ):
    receipts = [(command, original)] if command is not None else []
    return {kind: fields for kind, fields in project_rows(receipts, operation)}


def project_rows(receipts, operation):
    manifest = {"managed_inventory": [], "captured_at": "2026-01-04T00:00:00Z",
                "source_incarnation": "00000000-0000-4000-8000-000000000024"}
    report = Refusals()
    bundle = SimpleNamespace(manifest=manifest)
    with closing(source_db()) as db, closing(Ledger(":memory:", bundle, refusals=report)) as ledger:
        db.execute("INSERT INTO metadata VALUES (?,?)",
                   (*operation["key"], canonical(operation["body"]["value"]).decode()))
        streams = Streams(bundle, db, ledger=ledger)
        for command, original in receipts:
            db.execute("INSERT INTO commands VALUES (?,?,?,?)",
                       (*command["key"], command["body"]["legacy_digest"], canonical(original).decode()))
        for command, _ in receipts:
            streams.line({"table": "commands", "label": command["disposition"]},
                         canonical(command) + b"\n", None, sha256())
        streams.line({"table": "metadata", "label": "command-operation:"},
                     canonical(operation) + b"\n", None, sha256())
        ledger.complete()
        report.finish()
        return [(kind, decode(fields)) for kind, fields in ledger.db.execute(
            "SELECT kind, fields FROM expected WHERE kind IN ('commands', 'operations')")]


def with_reply(command, reply):
    disposition, _, result = command_projection(reply)
    command["disposition"] = disposition
    command["body"]["result"] = result
    return command


def failed_receipt(*, pruned=False, anchor=True):
    command, operation = fixture()
    value = operation["body"]["value"]
    slot = operation_id(value["principal"], "error:" + value["operation_id"])
    value.update(state="failed", error_result_command_id=slot)
    if anchor:
        operation["body"]["command_anchor"] = {
            "principal": value["principal"], "command_id": value["command_id"], "method": value["method"],
            "intent_digest": value["digest"], "operation_id": value["operation_id"],
            "project_id": value["project_id"], "source_incarnation": value["incarnation"],
            "semantic_commit": False,
        }
    reply = ({"pruned": True, "retention_days": 30} if pruned else
             {"command_id": value["command_id"], "error": {"code": "INVALID_INPUT", "message": "Fictional failure."}})
    command["key"][1] = slot
    command["source_ordinal"] = "1" if anchor else "2"
    command["body"]["legacy_digest"] = error_digest(value["digest"])
    return with_reply(command, reply), operation, reply


class OperationProjection(unittest.TestCase):
    def test_private_errors_stay_at_the_derived_key_and_replay_via_the_original(self):
        for pruned in (False, True):
            with self.subTest(pruned=pruned):
                error, operation, reply = failed_receipt(pruned=pruned)
                rows = project_rows([(error, reply)], operation)
                value = operation["body"]["value"]
                commands = {row["command_id"]: row for kind, row in rows if kind == "commands"}
                self.assertEqual(set(commands), {value["command_id"], error["key"][1]})
                parent, private = commands[value["command_id"]], commands[error["key"][1]]
                self.assertEqual((parent["state"], parent["legacy_digest"]), ("accepted", value["digest"]))
                self.assertEqual((private["receipt_kind"], private["state"]),
                                 ("operation_error", "expired" if pruned else "failed"))
                self.assertFalse(private["semantic_committed"])
                self.assertEqual(private["_body"], sha256(canonical(
                    None if pruned else error["body"]["result"])).hexdigest())
                self.assertEqual(dict(rows)["operations"]["error_command_id"], error["key"][1])

    def test_successful_retry_keeps_its_receipt_and_the_historical_private_error(self):
        error, operation, reply = failed_receipt(anchor=False)
        operation["body"]["value"]["state"] = "succeeded"
        successful, _ = fixture()
        success = {"data": {"id": "fictional-attachment"}}
        rows = project_rows([(with_reply(successful, success), success), (error, reply)], operation)
        commands = {row["command_id"]: row for kind, row in rows if kind == "commands"}
        self.assertEqual(commands[successful["key"][1]]["state"], "succeeded")
        self.assertEqual(commands[error["key"][1]]["receipt_kind"], "operation_error")
        self.assertEqual(dict(rows)["operations"]["state"], "succeeded")

    def test_saved_command_identity_requires_each_part_of_the_operation_proof(self):
        for part in ("row-principal", "row-key", "row-digest", "original-command",
                     "operation-principal", "operation-id", "operation-link", "result-kind"):
            error, operation, reply = failed_receipt()
            value = operation["body"]["value"]
            other_id = "00000000-0000-4000-8000-000000000025"
            with self.subTest(part=part):
                if part == "row-principal":
                    error["key"][0] = "another-principal"
                elif part == "row-key":
                    error["key"][1] = other_id
                elif part == "row-digest":
                    error["body"]["legacy_digest"] = "2" * 64
                elif part == "original-command":
                    reply["command_id"] = other_id
                elif part == "operation-principal":
                    value["principal"] = "another-principal"
                elif part == "operation-id":
                    value["operation_id"] = other_id
                elif part == "operation-link":
                    del value["error_result_command_id"]
                else:
                    reply.pop("error")
                with self.assertRaisesRegex(Refusal, "SQLite (saved command identity|private operation error)"):
                    project_rows([(with_reply(error, reply), reply)], operation)

    def test_reverse_operation_proof_rejects_an_error_whose_reply_names_the_slot(self):
        error, operation, reply = failed_receipt()
        reply["command_id"] = error["key"][1]
        with closing(source_db()) as db:
            db.execute("INSERT INTO commands VALUES (?,?,?,?)",
                       (*error["key"], error["body"]["legacy_digest"], canonical(reply).decode()))
            with self.assertRaisesRegex(Refusal, "SQLite private operation error result differs"):
                source_operation_evidence(db, operation["key"][0], operation["body"]["value"],
                                          operation["body"]["value"]["incarnation"])

    def test_private_error_does_not_use_the_attachment_expiry_marker(self):
        error, operation, _ = failed_receipt(pruned=True)
        reply = {"attachment_read_expired": True}
        with self.assertRaisesRegex(Refusal, "SQLite private operation error result differs"):
            project_rows([(with_reply(error, reply), reply)], operation)

    def test_source_scan_collects_operation_error_refusals_without_row_details(self):
        error, operation, reply = failed_receipt()
        with closing(source_db()) as db:
            db.execute("INSERT INTO commands VALUES (?,?,?,?)",
                       (*error["key"], "2" * 64, canonical(reply).decode()))
            db.execute("INSERT INTO metadata VALUES (?,?)",
                       (*operation["key"], canonical(operation["body"]["value"]).decode()))
            db.execute("INSERT INTO commands VALUES (?,?,?,?)",
                       ("another-principal", error["key"][1], error["body"]["legacy_digest"], canonical(reply).decode()))
            report = scan_source(db, measure=True)
        self.assertEqual(report.entries, [])
        self.assertEqual(report.total, 3)
        self.assertEqual(set(report.counts), {
            ("commands", "result/command_id", "SQLite private operation error slot differs"),
            ("commands", "result/command_id", "SQLite saved command identity lacks operation proof"),
            ("metadata", "value/error_result_command_id", "SQLite private operation error slot differs"),
        })

    def test_retired_attachment_read_preserves_success_without_commit_or_result(self):
        fields = project(*fixture())
        operation, command = fields["operations"], fields["commands"]
        self.assertEqual(operation["state"], "succeeded")
        self.assertFalse(operation["outcome_unknown"] or operation["recoverable"])
        self.assertIsNone(operation["grant_generation"])
        self.assertIsNone(operation["error_command_id"])
        self.assertEqual(command["state"], "expired")
        self.assertFalse(command["semantic_committed"])
        self.assertEqual(command["_body"], sha256(b"null").hexdigest())
        self.assertEqual(operation["terminal_at"], "2026-01-02T03:04:06.000000+00:00")
        self.assertEqual(command["replay_until"], "2026-01-03T03:04:06.000000+00:00")

    def test_retirement_does_not_relax_scope_incarnation_or_parent_checks(self):
        for key, value, message in (
            ("method", "backup_create", "operation terminal success lacks proof"),
            ("incarnation", "00000000-0000-4000-8000-000000000025", "operation terminal success lacks proof"),
            ("digest", "2" * 64, "operation's command parent differs"),
        ):
            with self.subTest(key=key):
                command, operation = fixture()
                operation["body"]["value"][key] = value
                with self.assertRaisesRegex(Refusal, message):
                    project(command, operation)

        command, operation = fixture()
        reply = {"error": {"code": "OPERATION_INTERRUPTED"}}
        with self.assertRaisesRegex(Refusal, "operation terminal success lacks proof"):
            project(with_reply(command, reply), operation, reply)

        command, operation = fixture()
        reply = {"project_id": "different-project", "data": {"id": "fictional-attachment"}}
        with self.assertRaisesRegex(Refusal, "operation's command parent differs"):
            project(with_reply(command, reply), operation, reply)

        _, operation = fixture()
        value = operation["body"]["value"]
        operation["body"]["command_anchor"] = {
            "principal": value["principal"], "command_id": value["command_id"], "method": value["method"],
            "intent_digest": value["digest"], "operation_id": value["operation_id"],
            "project_id": value["project_id"], "source_incarnation": value["incarnation"],
            "semantic_commit": False,
        }
        with self.assertRaisesRegex(Refusal, "operation terminal success lacks proof"):
            project(None, operation)

    def test_proven_receipts_keep_commit_and_running_work_stays_fenced(self):
        for reply in ({"pruned": True}, {"data": {"id": "fictional-attachment"}}):
            command, operation = fixture()
            fields = project(with_reply(command, reply), operation, reply)
            self.assertTrue(fields["commands"]["semantic_committed"])
            self.assertEqual(fields["operations"]["state"], "succeeded")

        command, operation = fixture()
        operation["body"]["value"]["state"] = "running"
        fields = project(command, operation)
        self.assertEqual(fields["operations"]["state"], "failed")
        self.assertEqual(fields["operations"]["interruption_code"], "OPERATION_RESTORED")
        self.assertTrue(fields["operations"]["outcome_unknown"])
        self.assertFalse(fields["commands"]["semantic_committed"])
