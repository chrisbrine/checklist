"""Generate only fictional Swift snapshots under the supplied isolated test path."""
import base64
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import sys
import uuid

ROOT = Path(sys.argv[1])
CASE = sys.argv[2]
CAPTURE = ROOT / "capture"
CAPTURE.mkdir(parents=True)
SCHEMA = Path(__file__).with_name("schema.sql")
FAMILIES = Path(__file__).with_name("families.txt").read_text().split()
STORE = "00000000-0000-4000-8000-00000000000a"
INCARNATION = "00000000-0000-4000-8000-00000000000b"
FOREIGN = "00000000-0000-4000-8000-00000000000c"
FENCE = "00000000-0000-4000-8000-00000000000d"
CAPTURE_ID = "00000000-0000-4000-8000-00000000000e"
BACKUP_ID = "00000000-0000-4000-8000-00000000000f"
COMMAND = "00000000-0000-4000-8000-000000000010"
DELETE = "00000000-0000-4000-8000-000000000011"
READ = "00000000-0000-4000-8000-000000000013"
PROJECT = "fixture-project"
TASK = "fixture-task"
DATE = "2026-12-01T20:00:00Z"
SENTINEL = "SYNTHETIC-CAPABILITY-FIXTURE"
CURSOR = "c1." + "SYNTHETIC_CURSOR_FIXTURE_" + "A" * (103 - len("SYNTHETIC_CURSOR_FIXTURE_"))
MEDIA_CURSOR = "ml1." + "SYNTHETICMEDIACURSOR".ljust(96, "A")
OBSERVED_CONTEXT = "mc1." + "SYNTHETICCONTEXTTOKEN".ljust(43, "A") + "="
OBSERVED_TYPE = "mt1." + "SYNTHETICTYPETOKEN".ljust(43, "A") + "="
READ_VERSION = "r2." + "SYNTHETICVERSIONTOKEN".ljust(43, "A") + "="
LINK_TARGET = "../../../../objects/synthetic.txt" if CASE == "link-escape" else "a.txt"


def sha(value):
    return hashlib.sha256(value).hexdigest()


def encoded(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def file_digest(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(131072), b""):
            digest.update(chunk)
    return digest.hexdigest()


def media_atom(text):
    value = text.encode()
    return str(len(value)).encode() + b":" + value


def media_canonical(value):
    def encode(value):
        if isinstance(value, dict):
            return media_atom("object") + media_atom(str(len(value))) + b"".join(
                media_atom(key) + encode(value[key]) for key in sorted(value)
            )
        if isinstance(value, list):
            return media_atom("array") + media_atom(str(len(value))) + b"".join(map(encode, value))
        if value is None:
            return media_atom("null")
        if isinstance(value, bool):
            return media_atom("bool") + media_atom("1" if value else "0")
        if isinstance(value, (int, float)):
            return media_atom("number") + media_atom(format(value, ".17g") if value else "0")
        return media_atom("text") + media_atom(value)

    return media_atom("checklist.media.canonical.v1") + encode(value)


db_file = CAPTURE / "database.sqlite"
db = sqlite3.connect(db_file)


def binary(a, b):
    a, b = a.encode(), b.encode()
    return (a > b) - (a < b)


db.create_collation("checklist_storage_v2", binary)
schema = SCHEMA.read_text()
if CASE == "unsupported-record-index":
    schema = schema.replace("CREATE TABLE records(id TEXT COLLATE checklist_storage_v2 PRIMARY KEY,",
                            "CREATE TABLE records(id TEXT COLLATE checklist_storage_v2 PRIMARY KEY DESC,")
db.executescript(schema)


def meta(key, value):
    db.execute("INSERT INTO metadata VALUES (?,?)", (key, value if isinstance(value, str) else encoded(value)))


def row(family, rowid, ident, project=PROJECT, revision=1, **fields):
    value = {"id": ident, "revision": revision, **fields}
    if project is not None:
        value["project_id"] = project
    db.execute("INSERT INTO records(rowid,id,project_id,type,revision,data) VALUES (?,?,?,?,?,?)",
               (rowid, ident, project, family, revision, encoded(value)))


def command(principal, ident, digest, result):
    db.execute("INSERT INTO commands VALUES (?,?,?,?)", (principal, ident, digest, encoded(result)))


def event(seq, ident, kind, data, project=PROJECT, entity=None):
    db.execute("INSERT INTO events VALUES (?,?,?,?,?,?,?,?)", (seq, ident, project, entity, "fixture-owner", kind, DATE, encoded(data)))


identity = dict(format_version=1, logical_store_id=STORE, incarnation=INCARNATION,
                database_generation=1, schema_revision=6, state="ready")
meta("store_identity", identity)
meta("incarnation", INCARNATION)
meta("schema_migrations", [{"migration_id": "0006-delivery-lookups", "phase": "applied", "to_version": 6}])
meta("cursor_seal_key", SENTINEL)
meta("ticket-cleanup-backup-seen:fixture-receipt", "9223372036854775807")
meta("ticket-cleanup-copy-retry-seen:fixture-receipt", "1")
meta("ticket-cleanup-cursor:" + PROJECT, "old-scan-cursor")
if CASE == "distinct-stream-names":
    meta("command-operation-purge-epoch", "singleton")
    meta("command-operation-purge-epoch:fixture", "scoped")

for index, kind in enumerate(FAMILIES, start=1):
    ident = f"fixture-{kind}"
    project = None if kind == "profile" else PROJECT
    order = -42 if kind == "project" else index
    fields = {}
    if kind == "task":
        fields = {"title": "Synthetic task", "planned_assignee": {"kind": "owner"}}
    if kind == "attachment":
        fields = {"mode": "managed", "availability": "available", "task_id": TASK,
                  "path": "objects/synthetic.txt", "size": 15, "sha256": sha(b"fixture content")}
    if kind == "source_execution":
        fields = {"state": "completed"}
    if kind == "source_capture":
        fields = {"task_id": TASK, "snapshot_path": f"source-captures/{PROJECT}/{ident}/source",
                  "files": [{"path": "a.txt", "kind": "file", "size": 15, "sha256": sha(b"fixture content")},
                            {"path": "b.txt", "kind": "symlink", "target": LINK_TARGET, "sha256": sha(LINK_TARGET.encode())}]}
    if kind == "storage_hold":
        fields = {"kind": "reader"}
    if kind == "storage_job":
        fields = {"kind": "archive_cleanup_cursor"}
    if kind == "session":
        fields = {"project_ids": [PROJECT], "access_token": SENTINEL}
    if kind == "import_record":
        fields = {"payload": {"source_envelope": {"receipt_id": "fixture-inert",
                   "signed_url": "https://invalid.example/?signature=" + SENTINEL,
                   "body": {"claim_token": SENTINEL, "title": "Inert nested title"}}}}
    if kind == "profile":
        fields = {"name": "Synthetic profile"}
    row(kind, order, ident, project, **fields)

row("message", 900, "m-🧾", task_id=TASK, body="non-BMP")
row("message", 901, "m-é", task_id=TASK, body="first Unicode spelling")
row("message", 902, "m-é", task_id=TASK, body="second Unicode spelling")
if CASE == "embedded-nul-id":
    row("message", 903, "m-a\0z", task_id=TASK, body="embedded NUL identity")
row("message", 904, "m-a", task_id=TASK, body="prefix identity")
row("tag", 905, "oversized", name="x" * 2_000_000)
row("tag", 906, "wide-revision", revision=9_007_199_254_740_993, name="wide")
if CASE == "typed-projection":
    row("media_review_type_revision", 907, "fixture-metadata-schema", schema={
        "schema_version": 1, "id": "fixture_type", "name": "Fixture type", "slots": [],
        "fields": [{"id": "qa_grade", "label": "Grade", "kind": "short_text", "required": False, "material": False},
                   {"id": "cost", "label": "Cost", "kind": "number", "required": False, "material": False},
                   {"id": "approved", "label": "Approved", "kind": "boolean", "required": False, "material": False},
                   {"id": "label_token", "label": "Label", "kind": "choice", "choices": ["normal"], "material": False},
                   {"id": "review_basis_base64", "label": "Business field", "kind": "short_text", "material": False}],
        "layout": {"kind": "generic"}, "max_candidates": 1,
    })
    media_target = {"item_id": "fixture-media_item", "type_revision_id": "fixture-metadata-schema",
                    "context_id": "fixture-media_review_context", "candidate_ids": ["fixture-media_candidate"],
                    "publication_ready": True,
                    "metadata": {"qa_grade": "data: QA prose", "cost": 3.25, "approved": True,
                                 "label_token": "normal", "review_basis_base64": "ordinary business text"}}
    row("media_item_target", 908, "fixture-metadata-target", **media_target)
    row("message", 909, "fixture-prose", task_id=TASK, body="data: this is a plain ticket note")
    row("import_record", 910, "fixture-cursor-import", payload={"source_envelope": {
        "body": {"previous_cursor": CURSOR, "previous_history_cursor": CURSOR, "title": "Safe history"}}})
    command("fixture-owner", "00000000-0000-4000-8000-000000000019", sha(b"synthetic projection"), {
        "data": {"source_envelope": {"body": {"previous_history_cursor": CURSOR,
                                              "title": "History", "metadata": {"unsafe_nested": {"claim_token": SENTINEL}},
                                              "details": {"message": "Media window " + MEDIA_CURSOR,
                                                          "reason": OBSERVED_CONTEXT, "title": OBSERVED_TYPE,
                                                          "version": READ_VERSION}}},
                 "target": media_target, "read_url": "data:application/octet-stream," + SENTINEL}})
if CASE == "media-intake-copies":
    entry = dict(id="fixture-intake-row", project_id=PROJECT, source_index=0, order=0,
                 name="synthetic.txt", stem="synthetic", path="/outside/synthetic.txt",
                 title="Fixture row", group_id="fixture-group",
                 status="valid", media_kind="text", slot_id="text", capture_state="uncommitted",
                 disposition="include", import_command_id="00000000-0000-4000-8000-00000000001a",
                 metadata={"qa_grade": "approved", "review_basis_base64": "ordinary business text",
                           "checked": True, "score": 3.25},
                 columns={"source_grade": "approved", "proof_label": "ordinary business text",
                          "review_basis_base64": "literal source text", "checked": True, "score": 3.25,
                          "empty": None})
    assignments = [
        {"field_id": field, "source": {"kind": "column", "column_id": column}}
        for field, column in (("qa_grade", "source_grade"), ("review_basis_base64", "proof_label"),
                              ("checked", "checked"), ("score", "score"))
    ]
    plan_shape = dict(intake_id="fixture-intake", plan_revision=1,
                      mapping={"input": "selected_files", "assignments": assignments}, rows=[entry])
    plan_fields = dict(**plan_shape, digest=sha(media_canonical(plan_shape)))
    plan = dict(id="fixture-intake-plan", project_id=PROJECT, revision=1, **plan_fields)
    current = dict(**entry, revision=1, plan_id=plan["id"], mapping_revision=1)
    row("media_intake_plan", 907, plan["id"], **plan_fields)
    row("media_intake_row", 908, entry["id"], **{
        key: value for key, value in current.items() if key not in ("id", "revision", "project_id")
    })
    intake = dict(id="fixture-intake", project_id=PROJECT, revision=1, state="preview",
                  plan_id=plan["id"], row_ids=[entry["id"]], rows=[current], plan=plan)
    command("fixture-owner", "00000000-0000-4000-8000-000000000019", sha(b"synthetic intake"), intake)
    command("fixture-owner", "00000000-0000-4000-8000-00000000001b", sha(b"intake reply"), {"data": intake})
if CASE in ("encoded-media-cursor", "encoded-media-proof"):
    audit_text = MEDIA_CURSOR if CASE == "encoded-media-cursor" else "data: retained material text"
    basis = media_canonical({"candidate_set": [], "material_metadata": {"qa_grade": audit_text}})
    definition = b"".join(map(media_atom, ("checklist.media.material-definition.v1", "fixture_type",
                                          "1", "qa_grade", "short_text", "0", "1", "0", "0", "0", "0")))
    row("media_item_target", 911, "fixture-encoded-target", metadata={"qa_grade": audit_text},
        content_basis_base64=base64.b64encode(basis).decode(), content_signature=sha(basis),
        material_definition_base64=base64.b64encode(definition).decode(), material_definition_signature=sha(definition))

digest = sha(b"synthetic original backup intent")
manifest_id = sha(b"synthetic backup manifest")
op_id = str(uuid.UUID(sha(("fixture-owner\0" + COMMAND).encode())[:32]))
retired = str(uuid.UUID(sha(("fixture-owner\0error:" + op_id).encode())[:32]))
operation = dict(operation_id=op_id, principal="fixture-owner", command_id=COMMAND, digest=digest,
    incarnation=FOREIGN if CASE in ("foreign-backup", "foreign-pruned") else INCARNATION,
    method="backup_create", state="failed", project_id=PROJECT, finished_at=DATE,
    error={"code": "OPERATION_INTERRUPTED", "details": {"reason": "service_restarted"}})
if CASE != "operation-anchor-no-slot":
    operation["error_result_command_id"] = retired
meta("command-operation:" + op_id, operation)
meta("backup-generation:" + BACKUP_ID, dict(operation_id=BACKUP_ID, manifest_sha256=manifest_id, state="complete"))
if CASE in ("backup-pruned", "foreign-pruned"):
    command("fixture-owner", COMMAND, digest, {"pruned": True, "retention_days": 30})
elif CASE not in ("operation-anchor", "operation-anchor-no-slot"):
    command("fixture-owner", COMMAND, digest, {"command_id": COMMAND, "data": {
        "format": "checklist-store-snapshot", "status": "complete", "manifest_sha256": manifest_id,
        "operation_id": BACKUP_ID, "path": "/outside/synthetic", "restore_supported": True
    }})
if CASE != "operation-anchor-no-slot":
    command("fixture-owner", retired, sha(("operation-error:" + digest).encode()), {
        "pruned": True, "retention_days": 30, "signed_url": SENTINEL
    })
command("fixture-owner", READ, sha(b"synthetic read intent"), {
    "command_id": READ, "data": {"id": "fixture-attachment", "content_base64": SENTINEL,
    "download_url": "https://invalid.example/?X-Amz-Signature=" + SENTINEL}
})
if CASE not in ("operation-anchor", "operation-anchor-no-slot"):
    event(2, "fixture-backup-event", "backup_created", {"command_id": COMMAND, "operation_id": BACKUP_ID,
          "manifest_sha256": manifest_id})
event(10, "fixture-edit-event", "group_edited", {"body": {"title": "Safe event history",
      "authorization": SENTINEL}, "event_cursor": SENTINEL, "revision": 9_007_199_254_740_993})
if CASE == "typed-projection":
    event(9, "fixture-cursor-event", "group_edited", {"body": {"title": CURSOR}})
if CASE == "swift-event-variants":
    variants = {
        **{"human_approval_" + verdict: {"review_id": "r", "manifest_id": "m", "attachment_id": "a"}
           for verdict in ("pass", "reject")},
        **{"finding_" + action: {"finding_id": "f", "resolution_id": "s", "review_id": "r"}
           for action in ("resolved", "rejected")},
        **{"message_" + stage: {"reaction": "thumbs_up"} for stage in ("acknowledged", "addressed")},
        **{"triage_orchestration_" + action: {"orchestration": {"id": "o", "progress": "data: checkpoint text",
                                                               "missed_note_windows": [{"native_closure_ref": "n", "cutover_ref": "c"}]},
                                              "member_claims_unchanged": True, "memberships_unchanged": True,
                                              "plan": action == "finish"}
           for action in ("start", "checkpoint", "finish", "takeover", "resume")},
        **{"epic_member_" + action: {"task_id": TASK, "from_epic_id": "origin"} for action in ("add", "remove", "move")},
        **{"task_" + action: {"origin": "agent", "reason": "synthetic reason"}
           for action in ("archive", "unarchive", "trash", "restore")},
        **{"review_" + verdict: {"review_id": "r", "review_request_id": "q", "manifest_id": "m",
                                 "reviewer": "fixture-owner", "submitted_draft": False, **extra}
           for verdict, extra in (("pass", {}), ("reject", {}), ("blocked", {"blocked_on": "reviewer"}),
                                  ("evidence_missing", {"reason": "missing artifact"}),
                                  ("not_run", {"reason": "no input", "check": "build"}))},
    }
    for seq, (kind, data) in enumerate(variants.items(), start=20):
        event(seq, kind, kind, data)
    event(80, "fixture-extra-event-field", "human_approval_pass", {"review_id": "r", "title": "unrelated"})
    event(81, "fixture-unknown-action", "human_approval_pass_preview", {"review_id": "r"})
    event(82, "fixture-bulk-prepare", "media_bulk_prepare", {}, entity="fixture-media_bulk_operation")
    event(83, "fixture-bulk-apply", "media_bulk_apply", {}, entity="fixture-media_bulk_receipt")
event(9_007_199_254_740_993, "fixture-deleted-event", "group_edited", {"title": "Deleted allocation"})
db.execute("DELETE FROM events WHERE id='fixture-deleted-event'")
db.execute("INSERT INTO cursors VALUES (?, ?, ?, ?, ?, ?)",
           (SENTINEL, "fixture-owner", "fixture-scope", 10, INCARNATION, 0.0))

receipt_id = "fixture-receipt"
page_generation = "00000000-0000-4000-8000-000000000014"
page_prefix = f"ticket-byte-page:{sha(receipt_id.encode())}:{page_generation}:"
page_id = page_prefix + "0000000000000000"
round_id = "deleted-fixture-round"
kept_attachment = {"attachment_id": "fixture-attachment", "task_id": TASK}
audit = dict(project_id=PROJECT, round_id=round_id, deleted=True, counts={"records": 2},
             kept_attachments=[], kept_attachment_count=1)
fresh_inline = CASE == "media-inline-fresh-state-mismatch"
historical_inline = CASE in ("media-inline-legacy-kept-missing", "media-inline-legacy-kept-extra",
                             "media-inline-legacy-kept-null")
unpaged = fresh_inline or historical_inline or CASE in ("kept-only", "media-graph-missing-objects", "media-graph-inline-objects")
inline_paged = CASE == "inline-paged" or CASE.startswith("media-inline-")
retired_graph = CASE in ("media-retired", "media-retired-missing-initial-files")
missing_second_initial = CASE == "media-retired-missing-initial-files"
if inline_paged:
    audit.pop("kept_attachment_count")
    audit.update(actor="fixture-owner", actor_kind="owner", reason="synthetic deletion",
                 preparation_seconds=0.125, preparation_timings={"graph_seconds": 0.0625},
                 kept_attachments=[kept_attachment, {**kept_attachment, "attachment_id": "second-fixture-attachment"}])
    if historical_inline or CASE == "media-inline-legacy-kept":
        audit.pop("kept_attachments")
    if historical_inline:
        for key in ("actor_kind", "preparation_seconds", "preparation_timings"):
            audit.pop(key)
    if CASE == "media-inline-null-kept-audit":
        audit["kept_attachments"] = None
headers = {} if unpaged else dict(descriptor_page_generation=page_generation,
               descriptor_page_prefix=page_prefix, descriptor_count=2 if missing_second_initial else 1)
if CASE != "media-graph-missing-objects":
    headers["objects"] = ([{"relative_path": "objects/inline.bin", "representation": "original", "state": "retained"}]
                          if CASE in ("media-paged-inline-objects", "media-graph-inline-objects") else [])
    if fresh_inline or historical_inline:
        headers["objects"] = [{"relative_path": "objects/old.bin", "representation": "original", "state": "pending"}]
if CASE != "media-graph-missing-cleanup-state" and not inline_paged:
    headers["media_graph_cleanup_state"] = "completed" if unpaged else "pending"
receipt_state = "pending" if fresh_inline else "completed"
if CASE != "orphan-page":
    row("storage_job", 952, receipt_id, kind="ticket_object_delete", cause="media_round_delete",
        state="deleting" if CASE == "deleting-receipt" else receipt_state, task_id=round_id, round_id=round_id,
        revision=2 if inline_paged and not fresh_inline else 1,
        parent_principal="fixture-owner", parent_command_id=DELETE, intent_digest=sha(b"delete fixture"),
        deletion=audit, **headers)
if CASE != "missing-page" and not unpaged:
    descriptor_path = "../fixture.bin" if CASE == "media-descriptor-traversal" else "objects/old.bin"
    descriptor_body = {"relative_path": descriptor_path, "representation": "original"}
    if CASE == "media-unavailable-descriptor":
        descriptor_body = {"representation": "original"}
    initial = {**descriptor_body, "status": "held", "reason": "pending_cleanup", "reasons": ["pending_cleanup"]}
    if CASE == "media-graph-file-missing-reasons":
        initial.pop("reasons")
    row("storage_job", 953, page_id, project="foreign-project" if CASE == "foreign-page" else PROJECT,
        kind="ticket_object_delete", cause="descriptor_page", state="descriptor_page",
        page_parent=receipt_id, page_generation=page_generation, page_offset=0, page_state="completed",
        objects=[{**descriptor_body, "state": "retained", "reasons": ["external_original"],
                  "stored_path": "/outside/synthetic-original"} if CASE == "media-unavailable-descriptor"
                 else {**descriptor_body, "state": "removed"}],
        **({} if inline_paged else {"media_initial_files": [initial]}))
    if missing_second_initial:
        row("storage_job", 954, page_prefix + "0000000000000001", kind="ticket_object_delete",
            cause="descriptor_page", state="descriptor_page", page_parent=receipt_id,
            page_generation=page_generation, page_offset=1, page_state="completed",
            objects=[{"relative_path": "objects/second.bin", "representation": "original", "state": "removed"}])
if CASE != "missing-kept" and not inline_paged:
    meta(f"media-round-deletion-kept:{receipt_id}:00000000", [kept_attachment])
reply = {"_media_deletion_receipt": receipt_id, "project_id": PROJECT, "round_id": round_id}
if inline_paged:
    first_file = {"relative_path": "objects/other.bin" if CASE == "media-inline-path-mismatch" else "objects/old.bin",
                  "representation": "display" if CASE == "media-inline-representation-mismatch" else "original",
                  "status": "held", "reason": "pending_cleanup", "reasons": ["pending_cleanup"]}
    if CASE == "media-inline-file-missing-reason":
        first_file.pop("reason")
    if CASE == "media-inline-file-missing-reasons":
        first_file.pop("reasons")
    reply = {**audit, "byte_deletion_receipt_id": receipt_id, "cleanup_state": "pending", "files": [first_file]}
    reply.setdefault("kept_attachments", [])
    if CASE == "media-inline-missing-cleanup-state":
        reply.pop("cleanup_state")
    if CASE == "media-inline-kept-removed":
        reply["kept_attachments"] = audit["kept_attachments"][1:]
    if CASE == "media-inline-kept-substituted":
        reply["kept_attachments"] = [{**kept_attachment, "attachment_id": "substituted-fixture-attachment"},
                                     audit["kept_attachments"][1]]
    if CASE == "media-inline-kept-reordered":
        reply["kept_attachments"] = audit["kept_attachments"][::-1]
    if CASE == "media-inline-reason-changed":
        reply["reason"] = "different synthetic deletion reason"
    if CASE == "media-inline-timing-changed":
        reply["preparation_timings"] = {"graph_seconds": 0.03125}
    if CASE in ("media-inline-legacy-kept-missing", "media-inline-explicit-kept-missing"):
        reply.pop("kept_attachments")
    if CASE == "media-inline-legacy-kept-extra":
        reply["kept_attachments"] = [kept_attachment]
    if CASE == "media-inline-legacy-kept-null":
        reply["kept_attachments"] = None
    if CASE == "media-inline-null-kept-audit":
        reply["kept_attachments"] = []
    if CASE in ("media-inline-fresh-state-mismatch", "media-inline-advanced-state-mismatch"):
        reply["cleanup_state"] = "completed"
if retired_graph:
    reply = {"pruned": True, "retention_days": 30}
    event(11, "fixture-deletion-event", "media_round_deleted", audit, entity=round_id)
command("fixture-owner", DELETE, sha(b"wrong digest" if CASE == "wrong-command-digest" else b"delete fixture"), reply)
journal = {
    "graph": "media-round-deletion-graph:fixture",
    "history": "media-round-deletion-history:fixture",
    "membership": "media-round-deletion-member:fixture",
    "handoff": "media-round-deletion-graph:fixture:handoff:00000000",
    "successor": "media-round-deletion-successor:fixture",
}
if CASE in journal:
    meta(journal[CASE], {"phase": "staging"})
if CASE == "unknown-key":
    meta("fixture-unregistered-namespace:untested", "{}")
if CASE == "unknown-record":
    row("fixture_new_type", 955, "unknown-fixture")
if CASE == "bad-high-water":
    db.execute("UPDATE sqlite_sequence SET seq = '3.5' WHERE name = 'events'")
if CASE == "unknown-event":
    event(7, "fixture-unknown-event", "future_fixture_variant", {"title": SENTINEL})
if CASE == "bad-json":
    db.execute("UPDATE records SET data=? WHERE id='fixture-task'",
               ('{"id":"fixture-task","id":"alternate","revision":1,"project_id":"fixture-project"}',))
if CASE in ("rss-small", "rss-ordered", "rss-inventory", "rss-shared"):
    extra_rows = 800_000 if CASE == "rss-ordered" else 1_000
    db.executemany("INSERT INTO records(rowid,id,project_id,type,revision,data) VALUES (?,?,?,?,?,?)", (
        (1000 + i, key, PROJECT, "message", 1, encoded({"id": key, "project_id": PROJECT, "revision": 1,
                                                        "task_id": TASK, "body": "test"}))
        for i in range(extra_rows) for key in (f"rss-message-{i:07d}",)
    ))
shared_owners = 48_000 if CASE == "rss-shared" else 0
for i in range(shared_owners):
    row("attachment", 5000 + i, f"rss-owner-{i:06d}", mode="managed", availability="available",
        task_id=TASK, path="objects/synthetic.txt", size=15, sha256=sha(b"fixture content"))
db.commit()
counts = {table: db.execute(f"SELECT count(*) FROM {table}").fetchone()[0]
          for table in ("records", "metadata", "commands", "events", "cursors")}
families = dict(db.execute("SELECT type,count(*) FROM records GROUP BY type"))
db.close()

object_path = "objects/synthetic.txt"
capture_path = f"source-captures/{PROJECT}/fixture-source_capture/source/"
managed = CAPTURE / "managed"
(managed / "objects").mkdir(parents=True)
(managed / capture_path).mkdir(parents=True)
(managed / object_path).write_bytes(b"fixture content")
(managed / capture_path / "a.txt").write_bytes(b"fixture content")
(managed / capture_path / "b.txt").symlink_to(LINK_TARGET)


def descriptor(relative, authority, value, target=None):
    info = dict(relativePath=relative, kind="file" if target is None else "symlink",
                expectedSHA256=sha(value), executable=False, authorities=[authority])
    if target is None:
        info["expectedSize"] = len(value)
    else:
        info["linkTarget"] = target
    return dict(descriptor=info, sha256=sha(value), size=len(value))


objects = [
    descriptor(object_path, "attachment:fixture-attachment:original", b"fixture content"),
    descriptor(capture_path + "a.txt", "source_capture:fixture-source_capture:fixture-source_capture:a.txt", b"fixture content"),
    descriptor(capture_path + "b.txt", "source_capture:fixture-source_capture:fixture-source_capture:b.txt", LINK_TARGET.encode(), LINK_TARGET),
]
objects[0]["descriptor"]["authorities"].extend(f"attachment:rss-owner-{i:06d}:original" for i in range(shared_owners))
if CASE == "omitted-descriptor":
    objects.pop(0)
if CASE == "traversal":
    objects[0]["descriptor"]["relativePath"] = "objects/../database.sqlite"
if CASE == "absolute":
    objects[0]["descriptor"]["relativePath"] = "/outside/synthetic"
if CASE == "ancestor-symlink":
    (managed / "objects").rename(ROOT / "swapped-ancestor")
    (managed / "objects").symlink_to(ROOT / "swapped-ancestor", target_is_directory=True)
if CASE == "file-symlink":
    (managed / object_path).rename(ROOT / "swapped-file")
    (managed / object_path).symlink_to(ROOT / "swapped-file")
if CASE == "missing-file":
    (managed / object_path).rename(ROOT / "missing-object")
if CASE == "fifo":
    (managed / object_path).rename(ROOT / "swapped-fifo")
    os.mkfifo(managed / object_path)
if CASE == "wrong-bytes":
    (managed / object_path).write_bytes(b"fiction content")


def compact(values):
    strings = set()
    for item in values:
        d = item["descriptor"]
        strings.update([item["sha256"], d["relativePath"], d["kind"], d["expectedSHA256"], *d["authorities"]])
        if "linkTarget" in d:
            strings.add(d["linkTarget"])
    strings = sorted(strings, key=lambda value: value.encode())
    index = {value: i for i, value in enumerate(strings)}
    contents = []
    entries = []
    for item in values:
        d = item["descriptor"]
        value = [index[item["sha256"]], item["size"]]
        if value not in contents:
            contents.append(value)
        entries.append([index[d["relativePath"]], index[d["kind"]], index[d["expectedSHA256"]],
                        d.get("expectedSize", -1), int(d["executable"]),
                        index.get(d.get("linkTarget"), -1), contents.index(value),
                        *(index[a] for a in d["authorities"])])
    previous = ""
    prefixes = []
    for value in strings:
        common = 0
        while common < min(len(value), len(previous)) and value[common] == previous[common]:
            common += 1
        prefixes.append([len(value[:common].encode()), value[common:]])
        previous = value
    return dict(strings=prefixes, contents=contents, entries=entries)


if CASE == "wal-header":
    with db_file.open("r+b") as database:
        database.seek(18)
        database.write(b"\x02\x02")

fmt = 2 if CASE == "compact-2" else 3 if CASE in ("compact-3", "rss-inventory") else 1
missing = {"authority": "source_execution:fixture-source_execution", "reason": "output_not_recorded"}
external = []
absences = [[0, 0, missing["authority"]]]
if CASE == "rss-inventory":
    prefix = "storage_job:fixture-storage_job:synthetic-absence-"
    absences.append([0, 0, prefix + "00000"])
    absences += [[0, len(prefix), f"{i:05d}"] for i in range(1, 35_000)]
    external = [f"storage_job:fixture-storage_job:synthetic-external-{i:05d}" for i in range(35_000)]
    for i in range(2048):
        path = f"objects/rss-fixture-{i:05d}.txt"
        os.link(managed / object_path, managed / path)
        objects.append(descriptor(path, f"storage_job:fixture-storage_job:synthetic-managed-{i:05d}", b"fixture content"))
manifest = dict(format=fmt, kind="checklist-store-snapshot", operationID=CAPTURE_ID, storeID=STORE,
                sourceRoot="/fictional/swift/source", schema=6, databaseSize=db_file.stat().st_size,
                databaseSHA256=file_digest(db_file), objects=objects if fmt == 1 else compact(objects),
                unavailable=[missing] if fmt != 3 else {"reasons": [missing["reason"]], "entries": absences},
                externalReferences=external, tableRows=counts, recordFamilies=families, capturedAt=DATE,
                managedLossProtocol=1)
manifest_bytes = encoded(manifest).encode()
(CAPTURE / "manifest.json").write_bytes(manifest_bytes)
(CAPTURE / "intent.json").write_text(encoded(dict(format=str(fmt), kind=manifest["kind"],
    operation_id=CAPTURE_ID, store_id=STORE, source_root=manifest["sourceRoot"])))
if CASE == "wal":
    (CAPTURE / "database.sqlite-wal").write_bytes(b"uncheckpointed synthetic bytes")
if CASE == "database-symlink":
    db_file.rename(ROOT / "swapped-database")
    db_file.symlink_to(ROOT / "swapped-database")
if CASE == "db-digest":
    with db_file.open("ab") as output:
        output.write(b"corrupt")
fence = dict(format="checklist-source-fence", version=1, fence_id=FENCE,
             source_incarnation=FOREIGN if CASE == "foreign-fence" else INCARNATION,
             source_manifest_sha256=sha(manifest_bytes), captured_at=DATE)
fence_bytes = encoded(fence).encode()
(ROOT / "fence.json").write_bytes(fence_bytes)
print(sha(fence_bytes))
