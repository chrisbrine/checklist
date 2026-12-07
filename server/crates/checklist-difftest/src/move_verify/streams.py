"""Compare sealed source streams to SQLite and to PostgreSQL's staged bytes."""

from collections import Counter
from decimal import Decimal
from functools import lru_cache
import hashlib
import json
from itertools import zip_longest
from pathlib import Path
import re

from evidence import NumberToken, canonical, exact, numeric_values, record_line, require, sha
from move_limits import LIMITS
from move_progress import pulse, report
from projection_frames import canonical_identity, staged_frame
from record_contract import wire_integer
from retention import command_deadline, command_marks
from destination_limits import check_command, check_event, check_metadata, check_record
from source_preflight import Refusals, inspect


ORDERED = {"project", "status", "tag", "group", "task", "message", "request", "delivery"}
TABLES = ("metadata", "records", "commands", "events", "cursors", "sqlite_sequence")
DISPOSITIONS = {"retained", "redacted", "status_only", "tombstoned", "excluded"}
LINE_KEYS = {"key", "revision", "disposition", "source_ordinal", "source_epic_payload", "body"}
UNKNOWN_EVENT = {"result_redacted": True, "reason": "unrecognized_event_variant"}
EXCLUDED_METADATA = set("""
cursor_seal_key ticket-cleanup-byte-project ticket-cleanup-byte-cursor: ticket-cleanup-cursor:
ticket-cleanup-next: ticket-cleanup-sweep-next: work-health-relay: backup-receipts-v5-vacuum
done-evidence-backup-attempt backup-automatic-prune-due managed-capture-paths-v3
""".split())
METADATA = EXCLUDED_METADATA | set("""
incarnation command-operation-purge-epoch command-operation-purge-epoch: ticket-cleanup-backup-seen:
triage-note-cutover: ticket-cleanup-copy-retry-seen: store_identity schema_migrations preupgrade_snapshot
restore_receipt checklist-orchestrator-designation command-operation: command_retention_marks storage-command:
storage-managed-loss: storage-copy-usage: storage-last-verified-backup storage-last-verified-rehearsal
storage-backup-capacity-attention storage-backup-missing-attachment-attention backup-generation:
backup-historical-catalog: backup-protected-history backup-retention-settings backup-automatic-prune-pending
backup-automatic-prune-last backup-automatic-prune-fenced: backup-prune-intent: backup-pruned:
done-evidence-backup-status ticket-cleanup-planning: ticket-cleanup-pass-results: ticket-cleanup-preparation:
ticket-cleanup-retries: ticket-cleanup-removal-fence: media-round-deletion-kept: ticket-cleanup-first:
""".split())
LEGACY_CAPABILITY = re.compile(
    r"c1\.[A-Za-z0-9_-]{103}|ml1\.[A-Za-z0-9+/]{40}|(?:mc1|mt1|r2)\.[A-Za-z0-9+/]{43}="
)


def portable_wire(value):
    """Encode a typed SQLite integer outside the interoperable range."""
    return str(value) if type(value) is int and abs(value) >= 2**53 else value


# These are the versioned portable field and literal-event registries. The
# verifier evaluates them against SQLite without invoking the exporter.
EXPORT_REGISTRY = Path(__file__).resolve().parents[3] / "checklist-cli-move/src/move_tool/export"
CAPABILITY_SUFFIXES = """
cursor cursors token tokenhash bookmark secret password privatekey signedurl capability callback handle
authorizationheader apikey signingkey credentials credential secretkey bearermaterial
""".split()
CAPABILITY_SUFFIXES = tuple(CAPABILITY_SUFFIXES)
CAPABILITY_NAMES = set("""
accesskey accesskeyid sessionkey cursorkey cursorsealkey verifierkey pairingkey environment env headers
bearer auth authorization stagingid stagingpath uploadurl downloadurl readurl uploadheaders localurl
securityscopedurl fileurl ownerkey newtoken base64 bytesbase64 contentbase64 inlinebytes filebytes
objectbytesbase64 plaintext encodedbytes eventcursor accesscursor nextcursor cursor contentbytes binary
ownerproof ownersignature bootstrapkey socketpath capabilities pairing challenge sessioncredential
workspacebookmark localcapabilities bearermaterial accesssecret capabilitydigest nonce recoverykey enrollmentsecret
""".split())
REDACTION_FILE = EXPORT_REGISTRY / "redaction.json"
REDACTION = json.loads(REDACTION_FILE.read_text())
ASCII_LOWER = str.maketrans("ABCDEFGHIJKLMNOPQRSTUVWXYZ", "abcdefghijklmnopqrstuvwxyz")
ORCHESTRATION = frozenset("""
id session_id principal session_authorization_generation execution_domain provider actor_display state started_at
revision previous_orchestration_id resumed_from_orchestration_id missed_note_orchestration_ids missed_note_windows
missed_note_delivery_pending native_closure_ref resume_reason progress takeover_from_orchestration_id takeover_reason
takeover_context takeover_notice owner_finish_reason recovery_finish_reason finished_by_principal
finished_by_authorization_generation last_checkpoint finished_at health_progress_at health_progress_id
health_progress_digest updated_at resumed_by_orchestration_id resumed_by_principal resumed_by_authorization_generation
taken_over_by_orchestration_id taken_over_by_session_id
""".split())
REVIEW = "review_id review_request_id manifest_id reviewer submitted_draft"
ORCHESTRATION_EVENT = "orchestration member_claims_unchanged memberships_unchanged"
EXACT_EVENTS = {
    "media_bulk_prepare media_bulk_apply": "",
    "human_approval_pass human_approval_reject": "review_id manifest_id attachment_id",
    "finding_resolved finding_rejected": "finding_id resolution_id review_id",
    "message_acknowledged message_addressed message_reaction": "reaction",
    "epic_member_add epic_member_remove epic_member_move": "task_id from_epic_id",
    "task_archive task_unarchive task_trash task_restore": "origin reason",
    "triage_orchestration_start triage_orchestration_checkpoint triage_orchestration_finish "
    "triage_orchestration_takeover triage_orchestration_resume": ORCHESTRATION_EVENT + " plan",
    "triage_orchestration_rebound triage_orchestration_taken_over": ORCHESTRATION_EVENT,
    "review_pass review_reject": REVIEW,
    "review_blocked": REVIEW + " blocked_on reason",
    "review_evidence_missing": REVIEW + " reason",
    "review_not_run": REVIEW + " reason check",
}
EVENT_FIELDS = {kind: frozenset(fields.split()) for kinds, fields in EXACT_EVENTS.items() for kind in kinds.split()}


@lru_cache
def registry(name):
    return frozenset((EXPORT_REGISTRY / name).read_text().split())


def private_locator(name, value, schema):
    text = value.lstrip(REDACTION["whitespace"]).translate(ASCII_LOWER)
    live = text.startswith(tuple(REDACTION["live_prefixes"])) or any(
        f"{separator}{query}" in text for separator in REDACTION["query_separators"]
        for query in REDACTION["query_prefixes"]
    )
    if name == "stored_path":
        return live or any(unsafe_component(part) for part in value.split("/"))
    return name in REDACTION["locators"] and (live or text.startswith("/") and (
        schema in {"command", "backup"} or name in REDACTION["absolute_private"]))


def unsafe_component(part):
    return part in {"", ".", ".."} or "\0" in part or len(part.encode()) > REDACTION["component_bytes"]


def private_control(char):
    return any(start <= char <= end for start, end in REDACTION["controls"])


def media_shape(obj, rule):
    if rule in ("media_item_target", "media_intake_row"):
        return rule
    if all(isinstance(obj.get(key), str) for key in ("import_command_id", "capture_state", "disposition")):
        index = numeric_values(obj.get("source_index"))
        if type(index) is int and 0 <= index < 2**64:
            return "media_intake_row"
    if isinstance(obj.get("item_id"), str):
        for left, right, arrays in (
            ("type_revision_id", "context_id", ("candidate_ids",)),
            ("target_id", "review_basis_signature", ("candidate_ids", "slots")),
        ):
            if all(isinstance(obj.get(key), str) for key in (left, right)) and any(
                isinstance(obj.get(key), list) for key in arrays
            ):
                return "media_item_target"
    return rule


def scalar_map(value, allow_null):
    if not isinstance(value, dict):
        return None
    return {key: item for key, item in value.items()
            if key.strip(REDACTION["whitespace"]) and len(key.encode()) <= 256 and not any(map(private_control, key))
            and not LEGACY_CAPABILITY.search(key)
            and (type(item) in (int, Decimal, float, bool, NumberToken) or (item is None and allow_null)
                 or (isinstance(item, str) and not LEGACY_CAPABILITY.search(item)))}


def projected_field(name, value, schema, allowed):
    normalized = re.sub(r"[^A-Za-z0-9]", "", name).lower()
    return (allowed is None or name in allowed) and not (
        normalized.endswith(CAPABILITY_SUFFIXES) or normalized in CAPABILITY_NAMES
        or LEGACY_CAPABILITY.search(name)
        or schema in ("command", "backup") and name in ("data", "bytes") and isinstance(value, (str, list))
        or isinstance(value, str) and (LEGACY_CAPABILITY.search(value) or private_locator(name, value, schema))
    )


def child_rule(name, rule):
    if isinstance(rule, frozenset) and name == "orchestration" and rule != ORCHESTRATION:
        return ORCHESTRATION
    if rule == ORCHESTRATION:
        if name == "missed_note_windows":
            return frozenset(("native_closure_ref", "cutover_ref"))
        if name == "takeover_notice":
            return frozenset(("message_id", "recipient_session_id", "deliveries", "delivery_status", "native_push"))
    return "dynamic" if name in registry("dynamic-fields.txt") else "known"


def project_source(value, schema, rule="known"):
    if isinstance(value, list):
        return [project_source(item, schema, rule) for item in value]
    if not isinstance(value, dict):
        return None if isinstance(value, str) and LEGACY_CAPABILITY.search(value) else value
    allowed = None if rule == "dynamic" else (
        rule if isinstance(rule, frozenset) else registry("backup-fields.txt" if schema == "backup" else "fields.txt")
    )
    shape = media_shape(value, rule)
    result = {}
    for name, item in value.items():
        if not projected_field(name, item, schema, allowed):
            continue
        if name == "material_metadata" or (name == "metadata" and shape in ("media_item_target", "media_intake_row")):
            result[name] = scalar_map(item, False)
        elif name == "columns" and shape == "media_intake_row":
            result[name] = scalar_map(item, True)
        else:
            result[name] = project_source(item, schema, child_rule(name, rule))
    return result


def check_projection(line, original, expected, default="retained"):
    disposition = default if exact(original, expected) else "redacted"
    require(line["disposition"] == disposition, "source projection disposition differs")
    return expected


def event_projection(original, kind):
    if (kind in EVENT_FIELDS or kind in registry("event-kinds.txt")) and isinstance(original, dict):
        return project_source(original, "event", EVENT_FIELDS.get(kind, "known"))
    return UNKNOWN_EVENT


def verify_payload(raw, line, original, expected, *, event=False):
    epic = "payload_too_large" if len(raw.encode()) > 2_000_000 else "valid"
    require(line["source_epic_payload"] == epic, "source Epic eligibility differs")
    exported = line["body"]["data"]
    if expected is UNKNOWN_EVENT:
        require(line["disposition"] == "redacted" and isinstance(exported, dict)
                and type(exported.get("result_redacted")) is bool,
                "unknown event redaction differs")
    else:
        if event:
            require(line["disposition"] != "redacted" or not exact(exported, UNKNOWN_EVENT),
                    "unexpected unknown event redaction")
        check_projection(line, original, expected)
    require(exact(exported, expected), "exported source payload differs")


def inspected(table, **columns):
    report = Refusals()
    check, row, prefix = inspect(columns, table, report)
    report.finish()
    return check, row, prefix


def command_projection(original):
    require(isinstance(original, dict), "SQLite command result is not an object")
    if original.get("attachment_read_expired") is True or (original.get("pruned") is True and "data" not in original):
        state = "attachment_read_expired" if original.get("attachment_read_expired") is True else "pruned"
        result = {state: True}
        days = numeric_values(original.get("retention_days"))
        if type(days) is int and 0 <= days < 2**64:
            result["retention_days"] = days
        return "tombstoned", "tombstoned", result
    body = original.get("data", original)
    body = body if isinstance(body, dict) else {}
    backup = body.get("format") == "checklist-store-snapshot" and body.get("status") == "complete"
    redacted = ("_attachment_read" in original or any(
        field in body for field in ("base64", "content_base64", "attachment_read", "read_handle")
    )) and not backup
    result = project_source(original, "backup" if backup else "command")
    base = "redacted" if redacted else "retained"
    state = "redacted" if not backup and not exact(original, result) else base
    return state, base, result


def source_record(db, family, line):
    from record_contract import FAMILIES
    require(family in FAMILIES, "unknown source record family")
    id_, = line["key"]
    source = db.execute("SELECT type,project_id,revision,rowid,data FROM records WHERE id=?", (id_,)).fetchone()
    require(source is not None, "export record has no SQLite row")
    kind, project, revision, ordinal, raw = source
    body = line["body"]
    require(exact((kind, portable_wire(revision), project), (family, line["revision"], body["project_id"])),
            "record family, scope or revision differs")
    require(set(body) == {"project_id", "data"}, "unexpected record fields")
    check, row, _ = inspected("records", type=kind, id=id_, project_id=project, revision=revision, data=raw)
    payload = row["data"]
    require(isinstance(payload, dict), "invalid SQLite record data")
    expected = project_source(payload, "record", family)
    check_record(check, row, expected)
    check.report.finish()
    verify_payload(raw, line, payload, expected)
    require(payload.get("id") == id_ and exact(payload.get("revision"), revision)
            and (payload.get("project_id") == project if project is not None else "project_id" not in payload),
            "SQLite record envelope differs")
    ordered = family in ORDERED or (family == "storage_job" and payload.get("cause") == "media_round_delete")
    require(exact(line["source_ordinal"], str(ordinal) if ordered else None), "record ordering differs")
    return source


def source_event(db, line):
    seq, id_ = line["key"]
    source = db.execute(
        "SELECT id,project_id,entity_id,actor,kind,occurred_at,data FROM events WHERE seq=?", (wire_integer(seq),)
    ).fetchone()
    body = line["body"]
    names = ("project_id", "entity_id", "actor", "kind", "occurred_at")
    require(exact(seq, portable_wire(wire_integer(seq))) and source is not None
            and exact((id_, *(body[key] for key in names)), source[:-1])
            and line["source_ordinal"] is None and line["revision"] is None, "event identity or scope differs")
    require(set(body) == {*names, "data"}, "unexpected event fields")
    check, row, _ = inspected("events", id=source[0], seq=wire_integer(seq), data=source[-1],
                              **dict(zip(names, source[1:-1], strict=True)))
    expected = event_projection(row["data"], row["kind"])
    check_event(check, row, expected)
    check.report.finish()
    verify_payload(source[-1], line, row["data"], expected, event=True)
    return source


def source_command(db, label, line):
    from operation_projection import check_source_error_binding

    principal, command = line["key"]
    source = db.execute("SELECT digest,result,rowid FROM commands WHERE principal=? AND command_id=?",
                        (principal, command)).fetchone()
    require(source is not None and source[0] == line["body"]["legacy_digest"], "legacy command digest differs")
    require(exact(line["source_ordinal"], str(source[2])), "legacy command source order differs")
    check, row, _ = inspected("commands", principal=principal, command_id=command, digest=source[0],
                              result=source[1])
    projection = command_projection(row["result"])
    check_source_error_binding(db, principal, command, source[0], row["result"])
    check_command(check, row, projection)
    check.report.finish()
    disposition, _, result = projection
    require(label == line["disposition"] == disposition and exact(
        line["body"], {"legacy_digest": source[0], "result": result}
    ), "legacy command result or disposition differs")
    return source


def source_metadata(db, label, line, incarnation):
    key, = line["key"]
    prefix, separator, identifier = key.partition(":")
    require(label in METADATA and label == prefix + separator and (not separator or identifier),
            "unknown source metadata family or namespace")
    require((line["disposition"] == "excluded") == (label in EXCLUDED_METADATA), "metadata exclusion differs")
    if line["disposition"] == "excluded" or label == "ticket-cleanup-copy-retry-seen:":
        row = db.execute("SELECT 1 FROM metadata WHERE key=?", (key,)).fetchone()
        value = True if label == "ticket-cleanup-copy-retry-seen:" else None
        require(row == (1,) and exact(line["body"], {"value": value}), "excluded or presence metadata differs")
        require(line["disposition"] == ("excluded" if label in EXCLUDED_METADATA else "retained"),
                "metadata presence disposition differs")
        return (value,)
    row = db.execute("SELECT value FROM metadata WHERE key=?", (key,)).fetchone()
    require(row is not None, "metadata has no SQLite row")
    check, decoded, _ = inspected("metadata", key=key, value=row[0])
    expected = decoded["value"]
    value = project_source(expected, "metadata")
    check_metadata(check, decoded, label, value)
    check.report.finish()
    if label in {"ticket-cleanup-backup-seen:", "triage-note-cutover:"}:
        value = expected = str(wire_integer(expected))
    check_projection(line, expected, value)
    body = {"value": value}
    if label == "command-operation:":
        from operation_projection import source_operation_evidence
        body.update(source_operation_evidence(db, key, expected, incarnation))
    require(exact(line["body"], body), "metadata value or operation evidence differs")
    return row


def source_line(db, table, label, line, incarnation=None):
    if table == "records":
        return source_record(db, label, line)
    if table == "events":
        return source_event(db, line)
    require(line["revision"] is None and line["source_epic_payload"] is None
            and (table == "commands" or line["source_ordinal"] is None),
            "invalid non-record line metadata")
    if table == "commands":
        return source_command(db, label, line)
    if table == "metadata":
        return source_metadata(db, label, line, incarnation)
    require(table == "sqlite_sequence" and line["key"] == ["events"], "invalid allocator line")
    row = db.execute("SELECT seq FROM sqlite_sequence WHERE name='events'").fetchone()
    require(row is not None and type(row[0]) is int and line["disposition"] == "retained" and exact(line["body"], {"seq": str(row[0])}),
            "SQLite event allocator differs")
    return row


def source_counts(db):
    tables = {name for name, in db.execute("SELECT name FROM sqlite_schema WHERE type='table'")}
    require(tables == set(TABLES), "SQLite table inventory differs")
    counts = {}
    for table in TABLES:
        counts[table], = db.execute(f"SELECT count(*) FROM {table}").fetchone()
    records = dict(db.execute("SELECT type,count(*) FROM records GROUP BY type"))
    event_head, = db.execute("SELECT coalesce(max(seq),0) FROM events").fetchone()
    allocators = db.execute("SELECT name,typeof(seq),seq FROM sqlite_sequence").fetchall()
    if allocators:
        name, kind, high_water = allocators[0]
        require(len(allocators) == 1 and name == "events" and kind == "integer" and high_water >= 0,
                "invalid SQLite allocator")
    else:
        high_water = 0
    return counts, records, event_head, high_water


def lines(stream):
    limit = LIMITS["sealed_line_bytes"]
    while data := stream.readline(limit + 1):
        require(len(data) <= limit and data.endswith(b"\n"), "invalid NDJSON frame")
        yield data


def check_staged(staged, data, line, table, ordinal):
    source_order = line["source_ordinal"] if table == "records" else None
    require(exact(staged, [ordinal, canonical_identity(table, line["key"]).hex(),
                          wire_integer(source_order) if source_order is not None else None, data[:-1].hex()]),
            "PostgreSQL staged bytes, identity or ordinal differs")


class Streams:
    def __init__(self, bundle, db, target=None, ledger=None):
        self.bundle, self.db, self.target, self.ledger = bundle, db, target, ledger
        self.seen = set()
        self.command_marks = command_marks(db)

    def verify(self, root):
        db = self.db
        manifest = self.bundle.manifest
        counts, record_counts, head, allocated = source_counts(db)
        require(exact((str(head), str(allocated)), (manifest["event_head"], manifest["sqlite_event_high_water"])),
                "SQLite and exported event frontier differ")
        totals, actual_records = Counter(), Counter()
        output = []
        for family in manifest["families"]:
            table, name = family["table"], family["label"]
            if table == "records":
                actual_records[name] = sum(family["counts"].values())
            result = self.family(root, family, counts["cursors"])
            output.append(result)
            report("sealed-families", len(output), "families")
            totals[table] += result["rows"]
        require(totals == Counter(counts), "SQLite and export table counts differ")
        require(+actual_records == Counter(record_counts), "SQLite and export record counts differ")
        for key, actual in (("tableRows", counts), ("recordFamilies", actual_records)):
            declared = self.bundle.capture.manifest.get(key)
            if declared is not None:
                expected = dict(declared)
                if key == "tableRows":
                    expected["sqlite_sequence"] = counts["sqlite_sequence"]
                require(+Counter(expected) == +Counter(actual), "capture count summary differs")
        return output

    def family(self, root, family, cursors):
        table, label, path = family["table"], family["label"], family["path"]
        if path is None:
            count = cursors if table == "cursors" else 0
            require(exact(family["counts"], {"excluded": count} if count else {}) and family["sha256"] == sha(b""),
                    "missing stream or cursor exclusion differs")
            return self.family_result(family, sha(b""), count)
        target_rows = self.target.staged(path) if self.target is not None else None
        source_hash, file_hash = hashlib.sha256(), hashlib.sha256()
        actual, previous, bytes_, largest = Counter(), None, 0, 0
        with root.regular(path) as stream:
            paired = zip_longest(lines(stream), target_rows) if target_rows is not None else (
                (data, None) for data in lines(stream)
            )
            for index, (data, staged) in enumerate(paired, 1):
                require(data is not None, "unexpected PostgreSQL staged row")
                line, previous = self.line(family, data, previous, source_hash)
                if self.ledger is not None and self.ledger.refusals is not None:
                    staged_frame(self.ledger.refusals, table, label, index, line, len(data))
                if target_rows is not None:
                    check_staged(staged, data, line, table, index)
                file_hash.update(data)
                actual[line["disposition"]] += 1
                bytes_ += len(data)
                largest = max(largest, len(data))
                pulse("sealed-rows", "rows", every=8192)
        require(file_hash.hexdigest() == family["sha256"] and exact(dict(actual), family["counts"])
                and bytes_ == wire_integer(self.bundle.files[path]["bytes"]), "family digest, size or dispositions differ")
        return self.family_result(family, source_hash.hexdigest(), sum(actual.values()), bytes_, largest)

    def family_result(self, family, source, rows, bytes_=0, largest=0):
        return {"table": family["table"], "family": family["label"], "source_sha256": source,
                "sealed_sha256": family["sha256"], "rows": rows, "dispositions": family["counts"],
                "stream_bytes": str(bytes_), "largest_line": str(largest),
                "target_staged_sha256": family["sha256"] if self.target is not None else None}

    def line(self, family, data, previous, source_hash):
        line = record_line(data)
        require(isinstance(line, dict) and set(line) == LINE_KEYS, "noncanonical export line")
        table, label = family["table"], family["label"]
        key = (wire_integer(line["key"][0]),) if table == "events" else tuple(line["key"])
        require(previous is None or previous < key, "record key order or uniqueness differs")
        if table in ("commands", "metadata"):
            tagged = table, key
            require(tagged not in self.seen, "duplicate identity across streams")
            self.seen.add(tagged)
        source = source_line(self.db, table, label, line, self.bundle.manifest["source_incarnation"])
        source_hash.update(canonical([line["key"], source]) + b"\n")
        if table == "commands":
            deadline = None if label == "tombstoned" else command_deadline(self.command_marks, line["source_ordinal"])
            if self.ledger is not None:
                self.ledger.command(line, deadline)
        elif self.ledger is not None:
            self.ledger.expect(table, label, line)
        return line, key
