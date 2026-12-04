"""Compare independently reconstructed typed rows and ordered child expansions."""

from collections import defaultdict
from datetime import datetime, timedelta
from uuid import UUID
from dataclasses import dataclass
import hashlib
import json
import sqlite3

from evidence import canonical, decode, exact, require, sha
from generations import GENERATION_FIELDS, Generations
from postgres import relation
from record_contract import MEDIA, REVISIONS, ROUTES, WORKFLOW, Route, pick, source_columns, target_column, source_row, time, transformed, wire_integer
from streams import UNKNOWN_EVENT


@dataclass(frozen=True)
class Layout:
    key: str = "id"
    body: str = "details"
    payload: str = ""
    where: str = "true"


TABLES = {
    "internal_receipts": Layout(payload="payload_id", where="r.family NOT IN ('move_verification','move_measurement')"),
    "workflow_records": Layout(payload="payload_id"),
    "media_records": Layout(payload="payload_id"),
    "manifests": Layout(payload="payload_id"),
    "cleanup_previews": Layout(payload="payload_id"),
    "storage_jobs": Layout(payload="legacy_payload_id"),
    "commands": Layout("principal command_id", "result", "payload_id"),
    "legacy_command_ids": Layout("command_id"),
    "events": Layout("seq", "payload"),
    "event_ids": Layout("seq"),
    "session_projects": Layout("session_id inbox_ordinal"),
    "conversation_participants": Layout("project_id conversation_id session_id"),
    "historical_file_scopes": Layout("project_id attempt_id ordinal"),
    "request_responses": Layout("project_id id", "payload"),
    "batch_members": Layout("project_id batch_id ordinal", "snapshot"),
    "manifest_contributors": Layout("project_id manifest_id ordinal", "snapshot"),
    "ticket_tags": Layout("project_id ticket_id tag_id"),
    "storage_job_items": Layout("job_id section ordinal", "descriptor"),
    "project_cleanup_heads": Layout("project_id"),
    "project_revisions": Layout(payload="payload_id"),
    "project_removal_fences": Layout("project_id"),
    "project_work_fences": Layout("project_id"),
    "triage_orchestrations": Layout("project_id id"),
    "storage_job_descriptor_pages": Layout("project_id job_id page_id"),
    "orchestrator_head": Layout("singleton"),
    "operations": Layout(),
    "epic_incoming_refs": Layout("source_kind source_id source_project_id target"),
    "epic_unproven_sources": Layout("source_kind source_id source_project_id"),
}

for scoped_table in """
attachments attempts batches cleanup_previews conversations deliveries direction_dispositions epics
findings handoffs human_requests import_records manifests messages project_revisions recipient_targets
relations review_requests reviews statuses tags tickets triage_memberships triage_orchestrations triages
""".split():
    current = TABLES.get(scoped_table, Layout())
    TABLES[scoped_table] = Layout("project_id id", current.body, current.payload, current.where)


EPIC_PROOF_TABLES = {"epic_incoming_refs", "epic_unproven_sources"}
EPIC_TRIGGER_TABLES = set("""
projects statuses tags epics triages tickets ticket_tags relations triage_memberships triage_orchestrations
attempts manifests review_requests reviews findings human_requests request_responses direction_dispositions
conversations conversation_participants messages handoffs deliveries attachments objects object_references
storage_holds project_revisions batches batch_members workflow_records import_records media_records events
""".split())
EPIC_TRIGGER_KEYS = {
    "batch_members": ("batch_id", "ordinal"),
    "ticket_tags": ("ticket_id", "tag_id"),
    "object_references": ("object_id", "ref_kind", "ref_id", "representation"),
    "conversation_participants": ("conversation_id", "session_id"),
}
# Render JSON proof values as text so SQL NULL and JSON null remain distinct.
SESSION_PROOF_JSON = """jsonb_build_object(
    'conversation_proof_location',r.conversation_proof_location::text,
    'reported_uuid_collision',r.reported_uuid_collision::text)"""
FENCED_COLUMNS = {
    "attempts": {"token_verifier": None, "token_epoch": 0, "authority_incarnation": None, "authority_epoch": None},
    "sessions": {"machine_id": None, "parent_session_id": None, "principal": None,
                 "reported_conversation_uuid": None, "conversation_proof_location": None,
                 "reported_uuid_collision": None},
    "session_projects": {"workspace_id": None},
    "media_records": {"owner_proof_id": None, "origin": None, "type_id": None, "round_id": None,
                      "item_id": None, "task_id": None, "authored_at": None},
    "messages": {"owner_proof_id": None, "author_session_id": None, "content_source": None},
    "operations": {"grant_generation": None, "intent_digest": None, "intent": None, "intent_payload_id": None,
                   "captured_removal_epoch": None, "error_receipt_kind": "operation_error"},
    "orchestrator_head": {"current_designation_id": None},
    "commands": {"digest": None, "admitted_at": None, "terminal_at": None,
                 "protected_refcount": 0, "media_redaction_job_id": None},
    "storage_jobs": {"last_backup_proof_order": None, "round_family": "media_round", "media_round_id": None,
                     "descriptor_page_generation": None, "item_count": None, "processed_count": None,
                     "selected_bytes": None, "retained_bytes": None, "cleared_bytes": None,
                     "last_error_code": None, "summary": {}},
    "storage_job_descriptor_pages": {"last_backup_proof_order": None},
    "backup_generations": {"manifest_object": None, "manifest_role": "operator_recovery", "cleanup_proof_order": None,
                           "verified_at": None, "upgrade_protection": None, "retirement": None,
                           "receipt_principal": None, "receipt_command_id": None},
    "storage_job_items": {"object_id": None, "size": None, "sha256": None},
    "internal_receipts": {"project_id": None, "subject_id": None, "state": None, "created_at": None, "payload_id": None},
    "import_records": {"receipt_family": "import_receipt", "payload_id": None},
    "project_revisions": {"payload_id": None},
    "workflow_records": {"task_id": None, "parent_id": None, "actor": None, "created_at": None},
    "cleanup_previews": {"historical": True},
    "tickets": {"health_due_at": None},
}
COLUMN_EXCLUSIONS = {
    # Independently validated by the replay-date or allocator check. These
    # values have target-generated origins, with no equivalent SQLite column.
    ("storage_jobs", "storage_order"): "Allocator date/order has no equivalent for ordinary jobs.",
    ("media_records", "storage_order"): "Allocator order has no equivalent for legacy media rows.",
}
PAYLOAD_COLUMNS = {table: [(layout.payload, layout.body)] for table, layout in TABLES.items() if layout.payload}


def text_members(value):
    if isinstance(value, dict):
        yield from (name for name in value if 1 <= len(name.encode()) <= 512 and "\0" not in name)
        for nested in value.values():
            yield from text_members(nested)
    elif isinstance(value, list):
        for nested in value:
            yield from text_members(nested)
    elif isinstance(value, str) and 1 <= len(value.encode()) <= 512 and "\0" not in value:
        yield value


class Ledger:
    def __init__(self, path, bundle, destination=None, epic_ids=(), private_refs=()):
        self.db = sqlite3.connect(path)
        self.db.execute("PRAGMA temp_store=FILE")
        self.db.execute("""CREATE TABLE expected (kind TEXT, key TEXT, family TEXT, fields TEXT, seen TEXT,
                        PRIMARY KEY(kind,key)) WITHOUT ROWID""")
        self.bundle = bundle
        self.epic_ids = frozenset(epic_ids)
        self.generations = Generations()
        self.waiting = []
        self.exits = {}
        self.triages = set()
        self.orchestrations = {}
        self.pages = {}
        self.metadata_rows = {}
        self.session_scopes = {}
        self.human_answers = {}
        self.request_answers = {}
        self.designation_answers = {}
        self.backup_events = {}
        self.backup_generations = {}
        self.kept = {}
        self.scopes = defaultdict(set)
        self.max_source_order = 0
        self.deletions = {}
        self.command_graph = {}
        self.cleanup = {}
        self.cleanup_previews = []
        self.cleanup_applied = defaultdict(list)
        self.cleanup_receipt_scopes = {}
        self.managed_loss = {}
        self.attachment_lost = {}
        self.object_sources = {}
        self.held_objects = set()
        self.job_rows = []
        self.tables = {route.table for route in ROUTES.values()} | set(TABLES) | {
            "project_revisions", "triage_memberships", "tickets", "epics", "triages", "backup_generations"
        }
        from garage import expected_objects
        from object_projection import ObjectProjection
        self.private_refs = private_refs
        self.object_links = expected_objects(bundle, destination, private_refs)[1] if destination else {}
        self.object_projection = ObjectProjection(self.db, self.object_links) if destination else None
        self.original_objects = {(link[1], link[5]): link for link in self.object_links.values()
                                 if link[4] == "attachment" and link[6] == "original"}
        self.generated_orders = set()
        self.payload_ids = set()
        self.wanted_objects = {(link[1], link[4], link[5]) for link in self.object_links.values()}
        self.finalized_originals = {(link[1], link[5]): link for link in self.object_links.values()
                                    if link[4] == "storage_job"}
        for item in bundle.manifest["managed_inventory"]:
            source = item["source"]
            if source["family"] == "attachment" and source["representation"] in ("", "original"):
                if item["state"] in {"cleaned", "settled_missing", "excluded"}:
                    self.attachment_lost[(source["project_id"], source["source_ref"])] = item["state"]

    def close(self):
        self.db.close()

    def row(self, table, family, fields, *, identical=False):
        fields = source_columns(fields)
        layout = TABLES.get(table, Layout())
        key = canonical([fields[name] for name in layout.key.split()]).decode()
        value = (table, key, family, canonical(fields).decode())
        if identical:
            self.db.execute("INSERT OR IGNORE INTO expected VALUES (?,?,?,?,NULL)", value)
        else:
            self.db.execute("INSERT INTO expected VALUES (?,?,?,?,NULL)", value)

    def expect(self, table, label, line):
        if table == "records":
            self.record(label, line)
        elif table == "events":
            self.event(line)
        elif table == "commands":
            self.command(line)
        elif table == "metadata":
            self.metadata(label, line)

    def record(self, family, line):
        body = line["body"]
        data, project, ident = body["data"], body["project_id"], line["key"][0]
        if self.object_projection is not None:
            self.object_projection.observe(family, project, ident, wire_integer(line["revision"]), data)
        self.generations.observe(family, data)
        if line["source_ordinal"] is not None:
            self.max_source_order = max(self.max_source_order, wire_integer(line["source_ordinal"]))
        if (project, family, ident) in self.wanted_objects:
            self.object_sources[project, family, ident] = wire_integer(line["revision"])
        if family == "storage_job" and (project, ident) in self.finalized_originals:
            from garage import check_finalized_original
            check_finalized_original(self.finalized_originals[project, ident], data)
        if family != "storage_job" or (data.get("cause") != "descriptor_page" and data.get("kind") != "archive_cleanup_cursor"):
            self.record_epic_source("record", ident, project, line["source_epic_payload"], data)
        if family == "project":
            self.row("project_work_fences", family, {"project_id": ident})
            self.row("project_removal_fences", family, {"project_id": ident, "epoch": 0})
        if family == "session":
            self.session_scopes[ident] = project
        if family in {"project", "task", "conversation", "group", "media_round"}:
            self.scopes[family, project].add(ident)
        if family in {"triage_membership_exit", "storage_job", "cleanup_job"}:
            from storage_projection import record_history
            record_history(self, family, line)
            return
        if family == "cleanup_preview":
            self.cleanup_previews.append(line)
            return
        if family in {*GENERATION_FIELDS, "conversation", "triage_membership_interval"}:
            self.waiting.append((family, line))
        else:
            self.record_ready(family, line)

    def record_ready(self, family, line):
        data, project = line["body"]["data"], line["body"]["project_id"]
        ident, revision = line["key"][0], wire_integer(line["revision"])
        if family == "group":
            route = Route("epics" if data["kind"] == "epic" else "triages", "key name created_at updated_at")
        elif family == "task":
            route = Route("tickets", "key epic_id status_id current_manifest_id title brief kind readiness priority sort_order "
                          "created_at updated_at closed_at close_activity_at purged_at")
        elif family in WORKFLOW:
            route = Route("workflow_records", "task_id actor")
        elif family in MEDIA:
            route = Route("media_records", "type_id round_id item_id task_id state authored_at=created_at")
        elif family in REVISIONS:
            route = Route("project_revisions", "created_at")
        elif family == "triage_membership_interval":
            route = Route("triage_memberships", "triage_id task_id joined_at actor")
        else:
            route = ROUTES[family]
        row = source_row(route, ident, project, revision, line["source_ordinal"], data)
        row = transformed(route, data, row)
        if family == "cleanup_preview":
            from storage_projection import applied_cleanup_job
            row["applied_job_id"] = applied_cleanup_job(self, project, data)
        from expansions import expand
        expand(self, family, data, row)
        self.row(route.table, family, row)

    def event(self, line):
        seq, ident = line["key"]
        body = line["body"]
        data = body["data"]
        self.generations.event(body["kind"], data)
        from expansions import remember_event
        remember_event(self, wire_integer(seq), body)
        self.remember_audit_event(wire_integer(seq), body | {"id": ident})
        row = {"seq": wire_integer(seq), "id": ident, "occurred_at": time(body["occurred_at"])}
        self.row("event_ids", "events", row)
        payload = data | {"origin": "legacy_human"} if data.get("origin") == "owner_verified" else data
        row |= pick(body, "project_id entity_id actor kind")
        row.update(owner_proof_id=None, entity_kind=None, entity_revision=None)
        self.record_epic_source("event", ident, body["project_id"], line["source_epic_payload"], payload)
        row["_body"] = sha(canonical(payload))
        row["_known_event"] = line["disposition"] != "redacted" or canonical(data) != canonical(UNKNOWN_EVENT)
        self.row("events", "events", row)

    def remember_audit_event(self, seq, body):
        kind, data = body["kind"], body["data"]
        if kind == "human_request_answered":
            self.human_answers[seq] = body
        elif kind == "backup_created":
            self.backup_events[body["id"]] = body
        elif kind == "checklist_orchestrator_answer_applied":
            key = (body["project_id"], data.get("request_id"), data.get("response_id"),
                   data.get("session_id"), wire_integer(data.get("designation_revision") or 0))
            self.designation_answers[key] = data

    def event_visibility(self, row, known):
        project, entity = row["project_id"], row["entity_id"]
        if not known or project is None:
            return "owner", None
        if entity in self.scopes["conversation", project]:
            return "conversation", entity
        if entity is None or entity == project or any(
            entity in self.scopes[family, project] for family in ("group", "task")
        ):
            return "project", None
        return "owner", None

    def command(self, line, deadline=None):
        principal, ident = line["key"]
        self.row("legacy_command_ids", "commands", {"command_id": str(UUID(ident))}, identical=True)
        result = line["body"]["result"]
        error = (result.get("error") or {}).get("code")
        tombstone = line["disposition"] == "tombstoned"
        state = "expired" if tombstone else "failed" if error is not None else "succeeded"
        row = {"principal": principal, "command_id": ident, "legacy_digest": line["body"]["legacy_digest"],
               "incarnation": self.bundle.manifest["source_incarnation"], "state": state, "outcome_code": error,
               "receipt_kind": "command", "replay_until": deadline,
               "project_id": result.get("project_id"), "method": result.get("method"),
               "semantic_committed": result.get("pruned") is True if tombstone else error is None,
               "_body": sha(canonical(None if tombstone else result))}
        result_data = result.get("data") or result
        if isinstance(result_data, dict):
            receipt = result_data.get("_media_deletion_receipt") or result_data.get("byte_deletion_receipt_id")
            if receipt:
                self.command_graph[receipt] = (row, result_data)
                return
        self.row("commands", "commands", row)

    def pop_command(self, principal, ident):
        key = canonical([principal, ident]).decode()
        result = self.db.execute("DELETE FROM expected WHERE kind='commands' AND key=? RETURNING fields",
                                 (key,)).fetchone()
        return decode(result[0]) if result is not None else None

    def metadata(self, label, line):
        from storage_projection import metadata_history
        metadata_history(self, label, line)

    def complete(self):
        self.generations.finish()
        for family, line in self.waiting:
            self.record_ready(family, line)
        self.waiting.clear()
        require(not self.exits, "membership exit has no source interval")
        from expansions import finish_orchestrations
        finish_orchestrations(self)
        from storage_projection import finish_history
        finish_history(self)
        if self.object_projection is not None:
            self.object_projection.finish()
        self.db.commit()

    def record_epic_source(self, kind, ident, project, source_status, body):
        reason = "invalid_payload" if body.get("status_only") is True else source_status
        key = {"source_kind": kind, "source_id": ident, "source_project_id": project}
        if reason not in ("valid", None):
            self.row("epic_unproven_sources", "epic_source_proof", key | {"reason": reason}, identical=True)
        for target in self.epic_ids.intersection(text_members(body)):
            self.row("epic_incoming_refs", "epic_source_proof", key | {"target": target}, identical=True)

    def verify(self, target):
        for table in sorted(self.tables - EPIC_PROOF_TABLES):
            self.verify_table(target, table)
        for table in ("objects", "object_references"):
            self.verify_table(target, table, proof_only=True)
        for table in sorted(EPIC_PROOF_TABLES):
            self.verify_table(target, table)
        require(self.db.execute("SELECT count(*) FROM expected WHERE seen IS NULL").fetchone() == (0,),
                "destination is missing projected rows")
        digests = defaultdict(hashlib.sha256)
        counts = defaultdict(int)
        for kind, key, family, seen in self.db.execute("SELECT kind,key,family,seen FROM expected ORDER BY kind,key"):
            digests[family].update(canonical([kind, key, seen]) + b"\n")
            counts[family] += 1
        return {family: {"rows": counts[family], "sha256": digest.hexdigest()}
                for family, digest in sorted(digests.items())}

    def verify_table(self, target, table, *, proof_only=False):
        layout = TABLES.get(table, Layout())
        physical = relation(table)
        where = layout.where
        full = "to_jsonb(r)"
        if table == "sessions":
            full += f" || {SESSION_PROOF_JSON}"
        if table in EPIC_TRIGGER_TABLES:
            full += " || jsonb_build_object('_epic_bytes',octet_length(to_jsonb(r)::text))"
        join = ""
        if layout.payload:
            full += " || jsonb_build_object('_payload',encode(p.sha256,'hex'))"
            join = f"LEFT JOIN checklist.payloads p ON p.id=r.{layout.payload}"
            if table in EPIC_TRIGGER_TABLES:
                full += """ || jsonb_build_object('_epic_payload_bytes',p.bytes,'_epic_payload',
                            CASE WHEN p.bytes<=2000000 THEN (SELECT encode(string_agg(f.data,''::bytea ORDER BY f.ordinal),'hex')
                                 FROM checklist.payload_parts f WHERE f.payload_id=p.id) END)"""
        query = f"SELECT {full} FROM {physical} r {join} WHERE {where}"
        for raw in target.rows(query):
            proof = {key: raw.pop(key) for key in tuple(raw) if key.startswith("_epic_")}
            if not proof_only:
                self.match(table, layout, raw, schema_columns=True)
            if table in EPIC_TRIGGER_TABLES:
                self.expected_epic_trigger(table, raw, proof)

    def expected_epic_trigger(self, table, raw, proof):
        kind = "event" if table == "events" else "record"
        project = raw.get("id") if table == "projects" else raw.get("project_id")
        if table in {"events", "epics"}:
            ident = raw["id"]
        else:
            fields = EPIC_TRIGGER_KEYS.get(table)
            source = [raw[column] for column in fields] if fields else raw["id"]
            ident = "source:" + sha(json.dumps([table, source], ensure_ascii=False).encode())
        payload = proof.get("_epic_payload")
        reason = None
        if max(proof["_epic_bytes"], proof.get("_epic_payload_bytes") or 0) > 2_000_000:
            reason = "payload_too_large"
        key = {"source_kind": kind, "source_id": ident, "source_project_id": project}
        if reason is not None:
            self.row("epic_unproven_sources", "epic_source_proof", key | {"reason": reason}, identical=True)
            return
        doc = {name: value for name, value in raw.items() if not name.startswith("_")}
        targets = set(text_members(doc))
        if payload is not None:
            targets.update(text_members(decode(bytes.fromhex(payload))))
        for target in targets:
            self.row("epic_incoming_refs", "epic_source_proof", key | {"target": target}, identical=True)

    def match(self, table, layout, raw, *, schema_columns=False):
        key = canonical([raw[name] for name in layout.key.split()]).decode()
        expected = self.db.execute("SELECT family,fields,seen FROM expected WHERE kind=? AND key=?",
                                   (table, key)).fetchone()
        require(expected is not None and expected[2] is None, f"unexpected or duplicate target row in {table}")
        family, expected, _seen = expected
        fields = decode(expected)
        if table == "events":
            fields["visibility"], fields["visibility_key"] = self.event_visibility(fields, fields.pop("_known_event"))
        checked = {field: target_column(field, raw[field]) for field in fields if field != "_body"}
        if "_body" in fields:
            checked["_body"] = raw.get("_payload") or sha(canonical(raw[layout.body]))
        computed = self.check_computed_columns(table, fields, raw)
        for field, value in self.check_fenced_fields(table, fields, raw).items():
            computed[field] = value
        if schema_columns:
            covered = set(checked) | set(computed)
            exclusions = {column for name, column in COLUMN_EXCLUSIONS if name == table}
            unexpected = set(raw) - covered - exclusions
            require(not unexpected, f"target {table} has unchecked columns: " + ", ".join(sorted(unexpected)))
        difference = {field for field in fields if not exact(fields[field], checked[field])}
        require(not difference, f"target {table}/{family} differs: " + ", ".join(sorted(difference)))
        actual = sha(canonical(checked | computed))
        self.db.execute("UPDATE expected SET seen=? WHERE kind=? AND key=?", (actual, table, key))

    def expected_row(self, table, *key):
        row = self.db.execute("SELECT fields FROM expected WHERE kind=? AND key=?",
                              (table, canonical(key).decode())).fetchone()
        require(row is not None, f"missing verified {table} reference")
        return decode(row[0])

    def object_retention(self, project, ticket):
        if ticket is None:
            return None
        row = self.expected_row("tickets", project, ticket)
        if row["closed_at"] is None:
            return None
        status = self.expected_row("statuses", project, row["status_id"]) if row["status_id"] else {}
        if not row["purged"] and status.get("category") not in {"done", "completed", "canceled", "cancelled"}:
            return None
        project_row = self.expected_row("projects", project)
        anchor = datetime.fromisoformat(row["closed_at"])
        return time((anchor + timedelta(days=project_row["closed_days"])).isoformat())

    def check_computed_columns(self, table, fields, raw):
        computed = {}
        if "_body" in fields:
            computed[TABLES.get(table, Layout()).body] = fields["_body"]
        if table == "operations":
            first = fields["method"] in {"backup_create", "media_round_delete", "restore_preview", "restore_create"}
            require(raw["first_terminal"] is first, "operation first-terminal contract differs")
            computed["first_terminal"] = first
        if (table, "storage_order") in COLUMN_EXCLUSIONS and "storage_order" not in fields:
            order = raw["storage_order"]
            require(type(order) is int and order > self.max_source_order and order not in self.generated_orders,
                    "generated storage order precedes or duplicates captured order")
            self.generated_orders.add(order)
            computed["storage_order"] = order
        return computed

    def check_fenced_fields(self, table, fields, raw):
        computed = {}
        for field, value in FENCED_COLUMNS.get(table, {}).items():
            if field not in fields:
                require(exact(raw[field], value), f"target {table} has unexpected {field}")
                computed[field] = value
        for pointer, inline in PAYLOAD_COLUMNS.get(table, ()):
            if raw[pointer] is not None:
                require(raw.get("_payload") is not None and raw[inline] in ({}, None),
                        f"target {table} has ambiguous payload storage")
                self.payload_ids.add(raw[pointer])
            computed[pointer] = raw.get("_payload")
            computed["_payload"] = raw.get("_payload")
        return computed
