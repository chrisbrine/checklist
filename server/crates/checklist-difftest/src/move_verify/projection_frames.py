"""Size the final source projections in the formats used by SQL verification."""

from evidence import canonical, decode, require
from move_limits import LIMITS
from record_contract import DIGEST_COLUMNS
from rendered_limits import Rendered, check_frame, hex_string, rendered_json_size, text_copy, verifier_size
from source_preflight import RecordCheck
from target_checks import APPLICATION_READS, OVERVIEW_SOURCE, SCHEMA_COLUMNS


# Target-generated columns with no source value, at their widest rendering: a
# newly allocated storage ordinal (a positive bigint) and the importing
# transaction's ID (migration 070224, an xid8 that JSON renders as a string).
# Rows are not compared on them.
GENERATED_WIDTHS = {
    "storage_jobs": {"storage_order": 2**63 - 1},
    "media_records": {"storage_order": 2**63 - 1},
    "commands": {"write_xid": str(2**64 - 1)},
    "operations": {"write_xid": str(2**64 - 1)},
}


def sql_columns(table, fields):
    from destination_limits import destination_types

    types = destination_types().get(table, {})
    row = {}
    for column, value in fields.items():
        if column.startswith("_"):
            continue
        if types.get(column) in {"text", "entity_id"}:
            value = text_copy(value)
        elif column in DIGEST_COLUMNS and isinstance(value, str):
            value = "\\x" + value
        elif isinstance(value, str) and "." in value and value.endswith("+00:00"):
            # Source timestamp fields are normalized to six digits for parity.
            if column.endswith("_at") or column in {"replay_until", "interruption_replay_until", "last_seen"}:
                value = value[:-6].rstrip("0").rstrip(".") + "+00:00"
        row[column] = value
    return row


def projected_frame(report, table, family, key, row, layout, body_sizes, epic):
    check = RecordCheck(report, family, key)
    proof_bytes = payload_projection(check, table, row, layout, body_sizes)
    for column, widest in GENERATED_WIDTHS.get(table, {}).items():
        row.setdefault(column, widest)
    # Operations derive this flag from their method.
    if table == "operations":
        row["first_terminal"] = False  # The wider boolean spelling.
    missing = SCHEMA_COLUMNS.get(table, frozenset()) - row.keys()
    if missing:
        require_json_columns(table, missing)
    reserve = LIMITS["verifier_envelope_bytes"] if missing else 0
    size = rendered_json_size(row) + reserve
    overlay = {}
    if epic:
        overlay["_epic_bytes"] = size
    if layout.payload:
        overlay["_payload"] = "0" * 64 if proof_bytes is not None else None
        if epic:
            overlay["_epic_payload_bytes"] = proof_bytes
            overlay["_epic_payload"] = (hex_string(proof_bytes) if proof_bytes is not None and
                                        proof_bytes <= LIMITS["epic_payload_proof_bytes"] else None)
    # Appending the overlay to the nonempty row replaces its braces with ", ".
    verifier_size(check, table, size + (rendered_json_size(overlay) if overlay else 0) + 1, ("data",))


def require_json_columns(table, missing):
    from destination_limits import destination_types

    types = destination_types().get(table, {})
    unmeasured = sorted(column for column in missing if types.get(column) in {"jsonb", "small_json"})
    require(not unmeasured, f"{table} JSON columns have no frame projection: " + ", ".join(unmeasured))


def payload_projection(check, table, row, layout, sizes):
    if sizes is None:
        return None
    encoded, rendered = sizes
    # Project revisions carry the nullable payload pointer in readback but
    # their importer writes details directly.
    if layout.payload and table != "project_revisions":
        if encoded > LIMITS["logical_payload_bytes"]:
            check.field(("data",), f"{table}.{layout.body} logical payload exceeds "
                        f"{LIMITS['logical_payload_bytes']} bytes", encoded)
        if encoded > LIMITS["inline_payload_bytes"]:
            row[layout.body] = None if table == "commands" else {}
            row[layout.payload] = "0" * 36
            payload_part_frames(check, encoded)
            return encoded
    row[layout.body] = Rendered(rendered)
    return None


def payload_part_frames(check, size):
    width = LIMITS["payload_part_bytes"]
    parts = (size + width - 1) // width
    for ordinal, length in ((parts - 2, width), (parts - 1, (size - 1) % width + 1)):
        if ordinal >= 0:
            check_frame(check, "payload_parts", ["0" * 36, size, parts, "0" * 64, ordinal, hex_string(length)])


def staged_frame(report, table, label, ordinal, line, data_bytes):
    identity = len(canonical_identity(table, line["key"]))
    order = line["source_ordinal"] if table == "records" else None
    check = RecordCheck(report, label, line["key"])
    check_frame(check, "move_import_rows",
                [ordinal, hex_string(identity), None if order is None else int(order), hex_string(data_bytes - 1)])


def canonical_identity(table, key):
    return canonical([table, key])


def application_frames(report, db):
    for name, _, expected in APPLICATION_READS:
        if name == "overview_requests":
            overview_frames(report, db)
            continue
        for raw, in db.execute(expected):
            row = decode(raw)
            check_frame(RecordCheck(report, name, row[:2]), name, row)


def overview_text_width(table, row):
    if table == "projects":
        return rendered_json_size(row.get("name"))
    if table == "tickets":
        return rendered_json_size(row.get("key") if row.get("key") is not None else "")
    return None


def overview_frames(report, db):
    # These fields may already have been cast from JSON to SQL text. Use their
    # precomputed wire widths so SQLite cannot normalize their numeric scale.
    query = """SELECT h.fields->>'$.project_id',h.fields->>'$.id',
                      COALESCE(t.source_text_width,2),p.source_text_width
               """ + OVERVIEW_SOURCE
    for project, request, ticket_key, project_name in db.execute(query):
        check = RecordCheck(report, "overview_requests", (project, request))
        check_frame(check, "overview_requests", [project, request, Rendered(ticket_key), Rendered(project_name)])


def derived_frames(report, table, family, key, fields, body):
    if table == "messages" and isinstance(body, dict) and body.get("canonical_record_invalid") is not True:
        received_frames(RecordCheck(report, family, key), fields, body.get("delivery_omissions"))
    if table == "storage_job_items":
        descriptor_frame(RecordCheck(report, family, key), fields, body)


def received_frames(check, fields, omissions):
    project, message = fields["project_id"], fields["id"]
    if not isinstance(omissions, list):
        return
    for ordinal, item in enumerate(omissions, 1):
        if (not isinstance(item, dict) or not isinstance(recipient := item.get("recipient_session_id"), str)
                or item.get("state") != "not_delivered_binding_stale"
                or item.get("project_id", project) != project or item.get("message_id", message) != message):
            continue
        routing = f"r:{message}:{ordinal}"
        row = {"project_id": project, "recipient": recipient, "sort_id": routing, "message_id": message,
               "sort_task": fields.get("task_id") or "", "visible": False, "sort_time": -(2**63),
               "receipt": {"recipient_session_id": recipient, "recipient_generation": "0" * 19,
                           "delivery_id": None, "routing_id": routing, "state": "not_delivered_binding_stale",
                           "transport_outcome": None, "recorded_at": fields.get("created_at"),
                           "updated_at": None, "acknowledged_at": None}}
        check_frame(check, "agents_received_rows", [0, row], ("data", "delivery_omissions", ordinal - 1))


def descriptor_frame(check, fields, body):
    section = fields["section"]
    if section not in {"delete_records", "delete_attachments", "delete_captures", "kept_attachments"}:
        return
    if body.get("borrowed") is True or body.get("borrowed") == "true":
        return
    member = body.get("attachment_id" if section == "kept_attachments" else "id")
    kind = text_copy(body.get("family")) if section == "delete_records" else "storage_hold"
    row = {"job_id": fields["job_id"], "section": section, "id": text_copy(member), "kind": kind,
           "target": False, "source_id": "source:" + "0" * 64}
    check_frame(check, "media_deletion_journal_members", [0, row], ("data", "descriptor"))
