"""Representation limits of the typed PostgreSQL move projection."""

from decimal import Decimal
from functools import lru_cache
from pathlib import Path
import re

from evidence import Refusal, canonical, number
from move_limits import LIMITS
from rendered_limits import rendered_json_size
from record_contract import MEDIA, REVISIONS, ROUTES, WORKFLOW, legacy_expiry, wire_integer


# The move frame is smaller than PostgreSQL's hard text/jsonb input limits.
BIGINT = (-(2**63), 2**63 - 1)
INTEGERS = {"smallint": (-(2**15), 2**15 - 1), "integer": (-(2**31), 2**31 - 1),
            "bigint": BIGINT, "revision_number": (1, BIGINT[1]), "byte_count": (0, BIGINT[1])}
OBJECT_KEY_BYTES = LIMITS["object_key_bytes"]
MANAGED_DESTINATION = {
    "project": ("project_icon", "icon"), "source_execution": ("source_execution", "output"),
    "source_capture": ("source_capture", "file"), "manifest": ("source_capture", "manifest-file"),
    "storage_job": ("attachment", "original"),
}
PRIVATE_STORAGE = {"pending_deletion", "stage:original", "stage:preview", "final:preview",
                   "uncommitted_recovery:original", "uncommitted_recovery:preview"}
INTEGER_TEXT = re.compile(r"-?(?:0|[1-9][0-9]*)")


@lru_cache(maxsize=1)
def destination_types():
    types = {}
    for line in Path(__file__).with_name("destination-types.txt").read_text().splitlines():
        if not line or line.startswith("#"):
            continue
        table, *columns = line.split()
        types[table] = dict(column.split("=") for column in columns)
    return types


def payload_size(check, table, column, value, path):
    length = len(canonical(value))
    limit = LIMITS["logical_payload_bytes"]
    if length > limit:
        check.field(path, f"{table}.{column} logical payload exceeds {limit} bytes", length)


def pg_scalar(check, table, field, value, path):
    if value is None:
        return
    kind = destination_types()[table].get(field)
    if kind == "entity_id":
        # ->> can render a JSON scalar or container; Rust's string-only routes
        # independently reject the wrong shape. Either way its text must fit.
        length = len(value.encode("utf-8")) if isinstance(value, str) else rendered_json_size(value)
        limit = LIMITS["entity_id_bytes"]
        if not 1 <= length <= limit:
            check.field(path, f"{table}.{field} outside entity_id (1–{limit} bytes)", length)
    elif table == "objects" and field in {"object_key", "trash_key"}:
        length = len(value.encode("utf-8"))
        if not 1 <= length <= OBJECT_KEY_BYTES:
            check.field(path, f"{table}.{field} outside 1–{OBJECT_KEY_BYTES} bytes", length)
    elif kind in INTEGERS:
        low, high = INTEGERS[kind]
        if (table, field) == ("projects", "closed_days"):
            low, high = 1, 36_500
        text = number(value) if isinstance(value, Decimal) else str(value)
        if len(text) > 20 or not INTEGER_TEXT.fullmatch(text) or not low <= int(text) <= high:
            check.field(path, f"{table}.{field} outside {kind} ({low} to {high})", len(text.encode("utf-8")))


def scalar_fields(check, table, value, path, fields):
    for field in fields.split():
        name, _, source = field.partition("=")
        name_in_source = source or name
        pg_scalar(check, table, name, value.get(name_in_source), (*path, name_in_source))


def check_source(check, table, row, prefix, joined):
    from streams import command_projection, event_projection, project_source

    if table == "records":
        payload = row["data"]
        if isinstance(payload, dict):
            projected = project_source(payload, "record", row["type"])
            check_record(check, row, projected)
            joined.record(row["type"], row["id"], projected)
        else:
            check.field(("data",), "record does not contain a JSON object", rendered_json_size(payload))
    elif table == "events":
        projected = event_projection(row["data"], row["kind"])
        check_event(check, row, projected)
    elif table == "commands":
        if isinstance(row["result"], dict):
            projection = command_projection(row["result"])
            check_command(check, row, projection)
            joined.command(row, projection[2])
        else:
            check.field(("result",), "command does not contain a JSON object", rendered_json_size(row["result"]))
    elif "value" in row:
        value = project_source(row["value"], "metadata")
        check_metadata(check, row, prefix, value)
        joined.metadata(row["key"], prefix, value)


def check_event(check, row, projected):
    scalar_fields(check, "events", row, (), "id project_id entity_id actor seq")
    if row["kind"].startswith("triage_orchestration_"):
        orchestration(check, projected.get("orchestration"), ("data", "orchestration"))


def check_command(check, row, projection):
    disposition, _, result = projection
    scalar_fields(check, "commands", row, (), "principal command_id")
    scalar_fields(check, "commands", result, ("result",), "project_id method")
    if disposition != "tombstoned":
        payload_size(check, "commands", "result", result, ("result",))


def check_metadata(check, row, label, value):
    key = row["key"]
    path = ("value",)
    if label in {"backup-generation:", "backup-historical-catalog:", "storage-managed-loss:"}:
        metadata_history(check, key, label, value, path)
    elif label in {"ticket-cleanup-planning:", "ticket-cleanup-pass-results:", "ticket-cleanup-first:"}:
        cleanup_metadata(check, key, label, value, path)
    elif label == "media-round-deletion-kept:" and isinstance(value, list):
        for offset, entry in enumerate(value):
            check_child(check, "items", entry, ("value", offset))
    elif label in {"ticket-cleanup-backup-seen:", "triage-note-cutover:"}:
        pg_scalar(check, "event_ids", "seq", value, path)
    elif label in {"restore_receipt", "checklist-orchestrator-designation", "command-operation:"}:
        metadata_other(check, label, value, path)


def metadata_history(check, key, label, value, path):
    if label == "backup-generation:" and isinstance(value, dict):
        pg_scalar(check, "backup_generations", "id", key, ("key",))
        scalar_fields(check, "backup_generations", value, path, "applied_event_head object_count logical_bytes")
    else:
        table = "internal_receipts" if label == "backup-historical-catalog:" else "workflow_records"
        pg_scalar(check, table, "id", key, ("key",))
        if label == "storage-managed-loss:" and isinstance(value, dict):
            scalar_fields(check, table, value, path, "project_id task_id")
        payload_size(check, table, "details", value, path)


def cleanup_metadata(check, key, label, value, path):
    table = "project_cleanup_heads"
    pg_scalar(check, table, "project_id", key.split(":", 1)[1], ("key",))
    if label == "ticket-cleanup-first:":
        pg_scalar(check, table, "first_receipt_id", value, path)


def metadata_other(check, label, value, path):
    if not isinstance(value, dict):
        return
    if label == "command-operation:":
        scalar_fields(check, "operations", value, path, "id project_id principal command_id method")
    elif label == "checklist-orchestrator-designation":
        scalar_fields(check, "orchestrator_head", value, path,
                      "revision grant_id=grantID confirmation_seq=confirmationSequence last_revocation_seq=lastRevocationSequence")
        registration = value.get("registration")
        if isinstance(registration, dict):
            scalar_fields(check, "session_projects", registration, (*path, "registration"),
                          "session_id=sessionID project_id=projectID")
            payload_size(check, "workflow_records", "details", registration, (*path, "registration"))
    else:
        payload_size(check, "workflow_records", "details", value, path)


SPECIAL = {
    "task": ("tickets", "epic_id status_id current_manifest_id sort_order"),
    "triage_membership_interval": ("triage_memberships", "task_id triage_id actor"),
    "triage_membership_exit": ("triage_memberships", "exit_id=id"),
    "storage_job": ("storage_jobs", "task_id parent_command_id parent_principal descriptor_page_generation "
                    "media_round_id selected_bytes retained_bytes cleared_bytes item_count processed_count"),
    "cleanup_job": ("storage_jobs", "task_id parent_command_id parent_principal selected_bytes retained_bytes "
                    "cleared_bytes item_count processed_count"),
}
DIRECT_FIELDS = {
    "review": "actor reviewer",
    "attempt": "authorization_generation",
    "request": "form_revision requester_session_id",
    "storage_hold": "owner_reference_id",
}
SPLIT_RECORDS = {"profile", "manifest", "storage_job", "cleanup_job", "cleanup_preview"} | MEDIA | WORKFLOW.keys()


def project_destination(family, payload):
    if family == "group":
        return ("epics" if payload.get("kind") == "epic" else "triages"), ""
    if family in MEDIA:
        return "media_records", "type_id round_id item_id task_id"
    if family in REVISIONS:
        version = "project_revision" if family == "project_context_revision" else family
        return "project_revisions", f"version={version}"
    if family in WORKFLOW:
        parent, actor, _ = WORKFLOW[family]
        return "workflow_records", f"task_id parent_id={parent or 'parent_id'} actor actor={actor}"
    if family in SPECIAL:
        return SPECIAL[family]
    if family in ROUTES:
        route = ROUTES[family]
        return route.table, route.fields + " " + DIRECT_FIELDS.get(family, "")
    return None, ""


def check_record(check, row, payload):
    family = row["type"]
    table, fields = project_destination(family, payload)
    if table is None:
        return
    scalar_fields(check, table, row, (), "id project_id revision")
    scalar_fields(check, table, payload, ("data",), fields)
    if family == "project":
        scalar_fields(check, table, payload.get("ticket_cleanup") or {}, ("data", "ticket_cleanup"), "closed_days")
    if family == "task" and isinstance(assignee := payload.get("planned_assignee"), dict):
        if assignee.get("kind") == "agent":
            scalar_fields(check, table, assignee, ("data", "planned_assignee"), "assigned_session_id=session_id")
    if family == "storage_hold" and payload.get("owner_id") is not None:
        scalar_fields(check, table, payload, ("data",), "owner_reference_id=owner_id")
    if family in {"storage_hold", "recipient_target"}:
        check_expiry(check, payload.get("expires_at"))
    split = family in SPLIT_RECORDS
    if split and has_direct_details(family, table, payload):
        payload_size(check, table, "details", payload, ("data",))
    for part, index, item in child_rows(family, payload):
        check_child(check, part, item, ("data", part, index))
    check_side_documents(check, family, payload)


def has_direct_details(family, table, data):
    if family in {"session", "triage_membership_interval", "triage_membership_exit"}:
        return False
    if family == "storage_job" and (data.get("cause") in {"media_round_delete", "descriptor_page"}
                                    or data.get("kind") == "archive_cleanup_cursor"):
        return False
    return destination_types()[table].get("details") == "small_json"


def check_expiry(check, value):
    try:
        legacy_expiry(value)
    except Refusal:
        check.field(("data", "expires_at"), "outside typed expiry timestamp", rendered_json_size(value))


def child_rows(family, data):
    groups = {"task": ("tag_ids",), "request": ("responses",), "manifest": ("contributors",),
              "batch": ("members",), "session": ("project_ids",), "conversation": ("participant_session_ids",),
              "storage_job": ("items", "objects", "originals", "previews", "media_initial_files"),
              "cleanup_job": ("items", "objects"), "group": ("orchestration_history",)}
    for part in groups.get(family, ()):
        if isinstance(data.get(part), list):
            yield from ((part, index, item) for index, item in enumerate(data[part]))
    if family == "storage_job" and data.get("cause") == "descriptor_page":
        for part in ("descriptors", "items", "objects", "originals", "previews"):
            if part not in groups[family] and isinstance(data.get(part), list):
                yield from ((part, index, item) for index, item in enumerate(data[part]))


ARRAY_IDS = {"project_ids": ("session_projects", "project_id"), "tag_ids": ("ticket_tags", "tag_id"),
             "participant_session_ids": ("conversation_participants", "session_id")}
CHILDREN = {
    "responses": ("request_responses", "payload", "id revision form_revision"),
    "contributors": ("manifest_contributors", "snapshot", "principal session_id execution_domain"),
    "members": ("batch_members", "snapshot", "task_id expected_revision=task_revision"),
    "items": ("storage_job_items", "descriptor", "size size=logical_bytes"),
    "objects": ("storage_job_items", "descriptor", "size size=logical_bytes"),
    "originals": ("storage_job_items", "descriptor", "size size=logical_bytes"),
    "previews": ("storage_job_items", "descriptor", "size size=logical_bytes"),
    "descriptors": ("storage_job_items", "descriptor", "size size=logical_bytes"),
    "media_initial_files": ("storage_job_items", "descriptor", "size size=logical_bytes"),
}


def check_child(check, part, item, path):
    if part in ARRAY_IDS:
        pg_scalar(check, *ARRAY_IDS[part], item, path)
    elif part == "orchestration_history":
        orchestration(check, item, path)
    elif isinstance(item, dict):
        table, _, fields = CHILDREN[part]
        scalar_fields(check, table, item, path, fields)


def orchestration(check, item, path):
    if isinstance(item, dict):
        table = "triage_orchestrations"
        scalar_fields(check, table, item, path, "id revision session_id prior_id=previous_orchestration_id")


def check_side_documents(check, family, data):
    if family == "group":
        orchestration(check, data.get("orchestration"), ("data", "orchestration"))
    elif family in {"storage_job", "cleanup_job"}:
        if isinstance(deletion := data.get("deletion"), dict):
            for index, item in enumerate(deletion.get("kept_attachments") or []):
                check_child(check, "items", item, ("data", "deletion", "kept_attachments", index))

def managed_destination(family, representation):
    if family == "attachment":
        return "attachment", representation
    return MANAGED_DESTINATION.get(family)


def object_key(project, ticket, kind, identifier, name):
    scope = f"projects/{project}/tickets/{ticket}" if ticket else f"projects/{project}/shared"
    return f"{scope}/{kind}/{identifier}/v1/{name}"


def managed_refusals(entries, private_refs=()):
    from source_preflight import RecordCheck, Refusals

    report = Refusals()
    for entry in entries:
        source = entry["source"]
        family, source_ref, representation = (source[name] for name in ("family", "source_ref", "representation"))
        if entry["state"] == "captured" and "bytes" in entry:
            maximum = LIMITS["multipart_part_bytes"] * LIMITS["multipart_max_parts"]
            size = wire_integer(entry["bytes"])
            if size > maximum:
                report.field(family, (source_ref,), ("source", "bytes"),
                             f"managed object exceeds {maximum} multipart bytes", size)
        if entry["state"] != "captured" or family == "metadata" or (family, source_ref, representation) in private_refs:
            continue
        if family == "storage_job" and representation in PRIVATE_STORAGE:
            continue
        target = managed_destination(family, representation)
        if target is not None:
            check_managed_source(RecordCheck(report, family, (source_ref,)), source, target)
    return report


def check_managed_source(check, source, target):
    kind, name = target
    project, ticket = source["project_id"], source["ticket_id"]
    for field in ("source_ref", "project_id", "ticket_id", "representation"):
        if isinstance(text := source[field], str):
            check.text(text, ("source", field))
    if check.valid:
        pg_scalar(check, "object_references", "ref_id", source["source_ref"], ("source", "source_ref"))
        pg_scalar(check, "objects", "project_id", project, ("source", "project_id"))
        pg_scalar(check, "objects", "ticket_id", ticket, ("source", "ticket_id"))
        ident = "0" * 36  # The destination derives a fixed-width UUID.
        pg_scalar(check, "objects", "object_key", object_key(project, ticket, kind, ident, name),
                  ("source", "object_key"))
