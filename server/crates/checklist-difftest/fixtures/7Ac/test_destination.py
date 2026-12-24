"""L2-only verification against a prepared 7Aa/7Ab fictional target."""

from contextlib import ExitStack
from pathlib import Path
import os
import re
import subprocess
import unittest
from unittest.mock import patch
from uuid import uuid4
import verify as verifier

from bundle import Bundle
from capture import open_capture
from cli import configuration
from evidence import Directory, Refusal
from garage import Garage
from postgres import import_prefix, literal, postgres
from record_contract import FAMILIES
from schema_audit import acl_digest, verify_definitions
from derived import VIEW_READS
from target_checks import read_cutover
from verify import verify


class Destination(unittest.TestCase):
    def setUp(self):
        if "CHECKLIST_MOVE_VERIFY_L2_PROFILE" not in os.environ:
            self.skipTest("needs a private disposable PostgreSQL and Garage profile")
        self.profile, _ = configuration(os.environ["CHECKLIST_MOVE_VERIFY_L2_PROFILE"])
        self.target = self.profile["destination"]
        self.identity = self.profile.get("fixture_identity")
        self.postgres, self.garage = postgres, Garage
        if self.identity is not None:
            import destination_transport

            self.postgres, self.garage = destination_transport.postgres, destination_transport.garage
            stack = ExitStack()
            self.addCleanup(stack.close)
            stack.enter_context(patch.object(verifier, "postgres", self.postgres))
            stack.enter_context(patch.object(verifier, "Garage", self.garage))
        with self.postgres() as read:
            self.assertRegex(read.one("SELECT to_jsonb(current_database())"), r"^move_[a-f0-9]{32}$")
            self.assertEqual(read_cutover(read, self.target)["mode"], "read_only")
        self.assertIs(self.profile.get("synthetic_disposable"), True)

    def check(self):
        identity = None
        if self.identity is not None:
            identity = verifier.receipt_identity(self.profile, run=self.identity["run_id"],
                                                 build=self.identity["verifier_build"]) | self.identity
        return verify(self.profile, identity=identity)

    def test_exact_receipt(self):
        outcome = self.check()
        self.assertEqual(outcome["status"], "verified")
        self.assertEqual(outcome["target"]["journal"]["mode"], "read_only")
        self.assertGreater(outcome["target"]["objects"]["references"], 0)
        self.assertEqual(outcome["promotion_proof"]["statement"]["discrepancies"], 0)
        # Leave an unfinished upload alongside the imported objects for fixture teardown.
        from fixture_garage import data_plane

        data_plane()
        client = Garage(self.target, 10).client
        client.create_multipart_upload(Bucket=self.target["bucket"], Key="fixture-unfinished-upload")

    def test_postgres_row_mutation(self):
        self.check()
        with self.postgres() as read:
            before = read.one("SELECT json_build_array(id,project_id,title) FROM checklist.tickets ORDER BY id LIMIT 1")
        ident, project, title = before
        where = f"id={literal(ident)} AND project_id={literal(project)}"
        try:
            self.mutate(f"UPDATE checklist.tickets SET title='7Ac changed title' WHERE {where}")
            with self.assertRaisesRegex(Refusal, "target tickets/task differs: title"):
                self.check()
        finally:
            original = "NULL" if title is None else literal(title)
            self.mutate(f"UPDATE checklist.tickets SET title={original} WHERE {where}")

        host = literal(str(uuid4()))
        sequence = "checklist.roster_machine_host_history_id_seq"
        for change, undo, refusal in (
            (f"INSERT INTO checklist.roster_physical_hosts VALUES ({host},'Fixture','linux')",
             f"DELETE FROM checklist.roster_physical_hosts WHERE computer_id={host}",
             "unexpected destination-only rows: roster_physical_hosts"),
            (f"SELECT nextval('{sequence}')", f"SELECT setval('{sequence}',1,false)",
             "destination allocator is not pristine: roster_machine_host_history_id_seq"),
        ):
            with self.subTest(refusal=refusal):
                self.mutate(change)
                try:
                    with self.assertRaisesRegex(Refusal, refusal):
                        self.check()
                finally:
                    self.mutate(undo)
        self.check()

    def test_pre_promotion_graph_reads_actual_rows_and_grants(self):
        with self.postgres() as db:
            grants = acl_digest(db)
            schema = verify_definitions(db, VIEW_READS, grants)
            expected = verifier.database_graph(db, schema)
            row = db.one("SELECT json_build_array(id,title) FROM checklist.tickets ORDER BY id LIMIT 1")
            target_seq = db.one("SELECT json_build_array(last_value,is_called) FROM checklist.epic_ref_targets_id_seq")
        ident, title = map(literal, row)
        try:
            self.mutate(f"UPDATE checklist.tickets SET title='7Ac graph fixture' WHERE id={ident}")
            with self.assertRaisesRegex(Refusal, "graph changed"):
                verifier.require_current_graph({"schema_acl_sha256": grants}, expected)
        finally:
            called = "true" if target_seq[1] else "false"
            self.mutate(
                f"UPDATE checklist.tickets SET title={title} WHERE id={ident}; "
                "DELETE FROM checklist.epic_ref_targets WHERE target='7Ac graph fixture' "
                "AND NOT EXISTS (SELECT FROM checklist.epic_ref_edges WHERE target=epic_ref_targets.id) "
                "AND NOT EXISTS (SELECT FROM checklist.epic_ref_shape_keys WHERE target=epic_ref_targets.id); "
                f"SELECT setval('checklist.epic_ref_targets_id_seq',{int(target_seq[0])},{called})"
            )
        verifier.require_current_graph({"schema_acl_sha256": grants}, expected)

        for target, permission, initially_public in (
            ("SCHEMA checklist", "USAGE", False),
            ("TABLE checklist.tickets", "SELECT", False),
            ("TABLE checklist.tickets", "SELECT (title)", False),
            ("FUNCTION checklist.ticket_contains(text,text,text)", "EXECUTE", True),
            ("DOMAIN checklist.entity_id", "USAGE", True),
        ):
            with self.subTest(target=target, permission=permission):
                grant = f"GRANT {permission} ON {target} TO PUBLIC"
                revoke = f"REVOKE {permission} ON {target} FROM PUBLIC"
                self.mutate(revoke if initially_public else grant)
                try:
                    with self.assertRaisesRegex(Refusal, "grants differ"):
                        verifier.require_current_graph({"schema_acl_sha256": grants}, expected)
                finally:
                    self.mutate(grant if initially_public else revoke)
        verifier.require_current_graph({"schema_acl_sha256": grants}, expected)
        self.check_role_grants()

    def check_role_grants(self):
        roles = [f"mv_{kind}_{uuid4().hex}" for kind in ("service", "reader", "bridge", "unrelated", "peer")]
        service, reader, bridge, unrelated, peer = roles
        self.mutate("; ".join(f"CREATE ROLE {role} NOLOGIN" for role in roles))
        try:
            self.mutate(f"GRANT USAGE ON SCHEMA checklist TO {service}; GRANT SELECT ON checklist.tickets TO {reader}")
            with self.postgres() as db:
                pinned = acl_digest(db)
            self.mutate(f"GRANT {unrelated} TO {peer}")
            with self.postgres() as db:
                self.assertEqual(acl_digest(db), pinned)
            for grant, revoke in (
                (f"GRANT {reader} TO {service}", f"REVOKE {reader} FROM {service}"),
                (f"GRANT {reader} TO {bridge}; GRANT {bridge} TO {service}",
                 f"REVOKE {reader} FROM {bridge}; REVOKE {bridge} FROM {service}"),
                (f"GRANT {reader} TO {service} WITH INHERIT FALSE, SET TRUE", f"REVOKE {reader} FROM {service}"),
                (f"GRANT {reader} TO {service} WITH ADMIN TRUE, INHERIT FALSE, SET FALSE", f"REVOKE {reader} FROM {service}"),
                (f"ALTER ROLE {service} BYPASSRLS", f"ALTER ROLE {service} NOBYPASSRLS"),
            ):
                with self.subTest(grant=grant):
                    self.mutate(grant)
                    try:
                        with self.postgres() as db, self.assertRaisesRegex(Refusal, "grants differ"):
                            verify_definitions(db, VIEW_READS, pinned)
                    finally:
                        self.mutate(revoke)
            with self.postgres() as db:
                self.assertEqual(acl_digest(db), pinned)
        finally:
            self.mutate(f"DROP OWNED BY {service},{reader}; DROP ROLE {','.join(roles)}")

    def test_imported_partition_uses_pinned_table_defaults(self):
        imported = "checklist.events_2026_12"
        added = "checklist.events_2038_02"
        with self.postgres() as db:
            self.assertTrue(db.one(f"""SELECT to_jsonb(EXISTS (
                SELECT FROM pg_class c, LATERAL aclexplode(c.relacl) a
                WHERE c.oid='{imported}'::regclass AND c.relowner='pg_database_owner'::regrole AND a.grantee=0
                GROUP BY c.oid HAVING array_agg(a.privilege_type ORDER BY a.privilege_type)
                                      =ARRAY['SELECT','UPDATE']))"""))
            self.assertFalse(db.one(f"""SELECT to_jsonb(EXISTS (
                SELECT FROM pg_class c, LATERAL aclexplode(c.relacl) a
                WHERE c.oid='{imported}'::regclass AND a.grantee=c.relowner AND a.privilege_type='DELETE'))"""))
            pinned = acl_digest(db)
        self.mutate(f"""SET LOCAL ROLE pg_database_owner;
                       CREATE TABLE {added} PARTITION OF checklist.events
                       FOR VALUES FROM ('2038-02-01 00:00:00+00') TO ('2038-03-01 00:00:00+00')""")
        try:
            with self.postgres() as db:
                verify_definitions(db, VIEW_READS, pinned)
            for scope in ("", " IN SCHEMA checklist"):
                with self.subTest(scope=scope):
                    defaults = f"ALTER DEFAULT PRIVILEGES FOR ROLE pg_database_owner{scope}"
                    self.mutate(defaults + " REVOKE SELECT ON TABLES FROM PUBLIC")
                    try:
                        with self.postgres() as db, self.assertRaisesRegex(Refusal, "grants differ"):
                            verify_definitions(db, VIEW_READS, pinned)
                    finally:
                        self.mutate(defaults + " GRANT SELECT ON TABLES TO PUBLIC")
            for privilege in ("DELETE", "INSERT (seq)"):
                with self.subTest(privilege=privilege):
                    self.mutate(f"GRANT {privilege} ON {imported} TO PUBLIC")
                    try:
                        with self.postgres() as db, self.assertRaisesRegex(Refusal, "partition grants differ"):
                            acl_digest(db)
                    finally:
                        self.mutate(f"REVOKE {privilege} ON {imported} FROM PUBLIC")
            with self.postgres() as db:
                verify_definitions(db, VIEW_READS, pinned)
        finally:
            self.mutate(f"DROP TABLE {added}")

    def test_postgres_journal_mutation(self):
        with self.postgres() as read:
            before = read.one("SELECT to_jsonb(event_head) FROM checklist.installation")
        self.assertIs(type(before), int)
        try:
            self.mutate("UPDATE checklist.installation SET event_head=event_head+1")
            with self.assertRaisesRegex(Refusal, "promotion journal mismatch: event_head"):
                self.check()
        finally:
            self.mutate(f"UPDATE checklist.installation SET event_head={before}")

    def test_garage_digest_mutation(self):
        self.check()
        garage = self.garage(self.target, 10)
        with open_capture(self.profile["capture"], self.profile["fence"], self.profile["fence_sha256"]) as capture:
            bundle = Bundle.load(self.profile["bundle"], capture, self.profile["manifest_sha256"], FAMILIES)
            file = next(row for path, row in bundle.files.items() if path.startswith("managed/") and int(row["bytes"]) > 0)
            with Directory(Path(self.profile["bundle"])) as directory, directory.regular(file["path"]) as stream:
                original = stream.read(1024)
                self.assertEqual(len(original), int(file["bytes"]))
            prefix = import_prefix(bundle, self.target["incarnation"])
            key = prefix + file["sha256"]
        if self.identity is not None:
            with self.postgres() as read:
                final_key = read.one("SELECT to_jsonb(object_key) FROM checklist.objects ORDER BY object_key LIMIT 1")
            for forbidden in (prefix + "namespace", final_key):
                with self.subTest(key=forbidden), self.assertRaisesRegex(Refusal, "disposable Garage PUT failed"):
                    garage.client.put_object(Bucket=garage.bucket, Key=forbidden, Body=b"forbidden")
        try:
            garage.client.put_object(Bucket=garage.bucket, Key=key, Body=bytes([original[0] ^ 1]) + original[1:])
            with self.assertRaisesRegex(Refusal, "Garage object bytes differ"):
                self.check()
            with self.assertRaisesRegex(Refusal, "Garage object bytes differ"):
                self.check()
        finally:
            garage.client.put_object(Bucket=garage.bucket, Key=key, Body=original)

    def test_typed_sort_order_object_fences_and_replay_deadline(self):
        for table, column, changed, row_filter, expected in (
            ("tags", "sort_order", "sort_order+1", "true", "sort_order"),
            ("objects", "hold", "NOT hold", "true", "hold or retention"),
            ("objects", "retain_until", "'2222-12-01T00:00:00Z'", "true", "hold or retention"),
            ("object_references", "linked_at", "linked_at+interval '1 microsecond'", "true", "references differ"),
            ("storage_holds", "object_id", "NULL", "object_id IS NOT NULL", "object_id"),
            ("commands", "replay_until", "clock_timestamp()+interval '30 days'",
             "state='succeeded' AND method IS DISTINCT FROM 'backup_create' AND replay_until IS NULL",
             "replay_until"),
        ):
            with self.subTest(table=table, column=column):
                self.mutate_column(table, column, changed, row_filter, expected)

    def mutate_column(self, table, column, changed, row_filter, expected):
        key = {
            "tags": ("project_id", "id"), "objects": ("id",), "storage_holds": ("id",),
            "commands": ("principal", "command_id"),
            "object_references": ("object_id", "ref_kind", "ref_id", "representation"),
        }[table]
        with self.postgres() as read:
            selected = read.one(f"SELECT json_build_array({','.join(key)}, {column}::text)"
                                f" FROM checklist.{table} WHERE {row_filter} ORDER BY {','.join(key)} LIMIT 1")
        where = " AND ".join(f"{field}={literal(value)}" for field, value in zip(key, selected, strict=False))
        try:
            self.mutate(f"UPDATE checklist.{table} SET {column}={changed} WHERE {where}")
            with self.assertRaisesRegex(Refusal, expected):
                self.check()
        finally:
            original = "NULL" if selected[-1] is None else literal(selected[-1])
            self.mutate(f"UPDATE checklist.{table} SET {column}={original} WHERE {where}")

    def test_epic_reference_proof_mutation(self):
        with self.postgres() as read:
            source, target = read.one("""SELECT json_build_array(e.source, e.target)
                                         FROM checklist.epic_ref_edges e
                                         JOIN checklist.epic_ref_targets t ON t.id = e.target
                                         WHERE EXISTS (SELECT FROM checklist.epics ep WHERE ep.id = t.target)
                                         ORDER BY e.source, e.target LIMIT 1""")
        try:
            self.mutate(f"DELETE FROM checklist.epic_ref_edges WHERE source={int(source)} AND target={int(target)}")
            with self.assertRaisesRegex(Refusal, "destination Epic reference set differs"):
                self.check()
        finally:
            self.mutate(f"INSERT INTO checklist.epic_ref_edges (source, target) VALUES ({int(source)}, {int(target)})")
        self.check()

    def test_agents_received_exact_receipts(self):
        from received import verify_received

        for prefix in ("d:", "r:"):
            with self.subTest(prefix=prefix):
                with self.postgres() as read:
                    self.assertGreaterEqual(verify_received(read)["rows"], 2)
                    row = read.one(f"""SELECT to_jsonb(r) FROM checklist.agents_received_rows r
                                      WHERE left(sort_id,2)={literal(prefix)}
                                      ORDER BY project_id,sort_id LIMIT 1""")
                where = f"project_id={literal(row['project_id'])} AND sort_id={literal(row['sort_id'])}"
                try:
                    self.mutate(f"DELETE FROM checklist.agents_received_rows WHERE {where}")
                    with self.postgres() as read, self.assertRaisesRegex(Refusal, "Received row or receipt"):
                        verify_received(read)
                finally:
                    from evidence import canonical
                    data = literal(canonical(row).decode())
                    self.mutate(f"""INSERT INTO checklist.agents_received_rows
                        SELECT * FROM jsonb_populate_record(NULL::checklist.agents_received_rows,{data}::jsonb)""")
                try:
                    self.mutate(f"UPDATE checklist.agents_received_rows SET receipt='{{}}' WHERE {where}")
                    with self.postgres() as read, self.assertRaisesRegex(Refusal, "Received row or receipt"):
                        verify_received(read)
                finally:
                    receipt = literal(canonical(row["receipt"]).decode())
                    self.mutate(f"UPDATE checklist.agents_received_rows SET receipt={receipt}::jsonb WHERE {where}")

    def test_foreign_schema_attached_partition(self):
        with self.postgres() as read:
            verify_definitions(read, VIEW_READS)
        self.mutate("CREATE SCHEMA move_extra")
        try:
            self.mutate("CREATE TABLE move_extra.events_2100_01 PARTITION OF checklist.events "
                        "FOR VALUES FROM ('2100-01-01') TO ('2100-02-01')")
            with self.postgres() as read, self.assertRaisesRegex(Refusal, "target catalog object kind requires a rule"):
                verify_definitions(read, VIEW_READS)
        finally:
            self.mutate("DROP SCHEMA move_extra CASCADE")

    def test_derived_definitions_and_media_members(self):
        from derived import VIEW_READS, verify_derived
        from schema_audit import verify_definitions

        view = "checklist.media_deletion_journal_members"
        with self.postgres() as read:
            verify_definitions(read, VIEW_READS)
            self.assertGreater(verify_derived(read)["media_deletion_journal_members"]["rows"], 0)
            definition = read.one(f"SELECT to_jsonb(pg_get_viewdef('{view}'::regclass, false))").removesuffix(";")
        try:
            self.mutate(f"CREATE OR REPLACE VIEW {view} AS SELECT * FROM ({definition}) members WHERE false")
            with self.postgres() as read:
                with self.assertRaisesRegex(Refusal, "target schema definition differs"):
                    verify_definitions(read, VIEW_READS)
                with self.assertRaisesRegex(Refusal, "media_deletion_journal_members derived parity differs"):
                    verify_derived(read)
        finally:
            self.mutate(f"CREATE OR REPLACE VIEW {view} AS {definition}")

        function = "checklist.media_deletion_source(text,jsonb)"
        try:
            self.mutate(f"ALTER FUNCTION {function} COST 101")
            with self.postgres() as read, self.assertRaisesRegex(Refusal, "target schema definition differs"):
                verify_definitions(read, VIEW_READS)
        finally:
            self.mutate(f"ALTER FUNCTION {function} COST 100")

        trigger = "media_terminal_sync_link"
        try:
            self.mutate(f"ALTER TABLE checklist.media_records DISABLE TRIGGER {trigger}")
            with self.postgres() as read, self.assertRaisesRegex(Refusal, "target schema definition differs"):
                verify_definitions(read, VIEW_READS)
        finally:
            self.mutate(f"ALTER TABLE checklist.media_records ENABLE TRIGGER {trigger}")

    def mutate(self, sql):
        target = self.target["incarnation"]
        self.assertIsNotNone(re.fullmatch("[0-9a-f-]{36}", target))
        # Recheck the disposable installation on the same connection used to write.
        guard = f"""DO $$ BEGIN IF current_database() !~ '^move_[a-f0-9]{{32}}$'
                   OR NOT EXISTS (SELECT FROM checklist.installation WHERE incarnation='{target}'
                        AND admission_mode='read_only') THEN RAISE EXCEPTION 'wrong test target'; END IF; END $$;"""
        transaction = ("BEGIN;\n" + guard + "\n" + sql + ";\nCOMMIT;").encode()
        if self.identity is not None:
            from destination_transport import invoke
            result = invoke("mutate", transaction)
        else:
            result = subprocess.run(["psql", "-X", "-w", "-qAt", "-v", "ON_ERROR_STOP=1"],
                                    input=transaction, capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, "disposable PostgreSQL verification fixture mutation failed")
