"""Stable fields of the documented SQLite-to-PostgreSQL record projections."""

from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from decimal import Decimal
import math
import re

from rendered_limits import JsonBody
from evidence import require


TIMESTAMP = re.compile(r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:[.][0-9]{1,6})?(?:Z|[+-][0-9]{2}:[0-9]{2})")
DIGEST_COLUMNS = {"digest", "sha256", "target_digest", "source_digest", "manifest_sha256"}
INTEGER_COLUMNS = frozenset("""
acceptance_revision actual_count applied_event_head attempt_count authorization_generation backup_keep_count
cleared_bytes closed_days confirmation_seq context_revision daily_days entity_revision expected_bytes expected_count
expected_pages expected_target_generation first_item form_revision generation inbox_ordinal item_count
last_backup_proof_order last_revocation_seq legacy_backup_seen_rowid logical_bytes newest_count next_epic_number
next_ticket_number next_triage_number object_count object_revision object_version ordinal part_count policy_revision
processed_count recipient_generation requester_generation retained_bytes revision selected_bytes seq session_generation
settings_revision size sort_order storage_order target_generation task_revision taxonomy_revision ticket_revision
triage_revision version workspace_revision
""".split())
DECIMAL_INTEGER = re.compile(r"(?:0|-?[1-9][0-9]*)")


def time(value):
    """Project a typed database instant at its declared microsecond precision."""
    if value is None:
        return None
    require(isinstance(value, str) and TIMESTAMP.fullmatch(value) is not None,
            "timestamp is not an offset ISO instant at microsecond precision")
    parsed = datetime.fromisoformat(value.removesuffix("Z") + ("+00:00" if value.endswith("Z") else ""))
    return parsed.astimezone(timezone.utc).isoformat(timespec="microseconds")


def swift_epoch_seconds(value):
    seconds = float(value)
    require(math.isfinite(seconds), "legacy timestamp is outside the supported range")
    fraction, whole = math.modf(seconds * 1_000_000)
    rounded = int(whole) + (int(math.copysign(1, fraction)) if abs(fraction) >= 0.5 else 0)
    return datetime.fromtimestamp(0, timezone.utc) + timedelta(microseconds=rounded)


def legacy_expiry(value):
    if type(value) in (int, Decimal):
        try:
            return time(swift_epoch_seconds(value).isoformat())
        except (OverflowError, ValueError):
            require(False, "legacy timestamp is outside the supported range")
    return time(value)


def typed_time(field, value):
    if field == "interruption_replay_until" and value == "infinity":
        return value
    if field.endswith("_at") or field in {"replay_until", "interruption_replay_until", "retain_until", "last_seen"}:
        return time(value)
    return value


def target_column(field, value):
    if field in DIGEST_COLUMNS and value is not None:
        require(type(value) is str and re.fullmatch(r"\\x[0-9a-f]{64}", value) is not None,
                "target digest is not PostgreSQL hex bytea")
        return value[2:]
    if field in INTEGER_COLUMNS and value is not None:
        require(type(value) is int, "target typed integer has a different JSON type")
    return typed_time(field, value)


def wire_integer(value):
    """Decode fields whose wire contract explicitly permits decimal integers."""
    if type(value) is int:
        return value
    require(type(value) is str and DECIMAL_INTEGER.fullmatch(value) is not None,
            "expected a canonical decimal integer")
    return int(value)


def source_columns(fields):
    return {field: wire_integer(value) if field in INTEGER_COLUMNS and value is not None else value
            for field, value in fields.items()}


def pick(body, fields):
    result = {}
    for field in fields.split():
        column, _, key = field.partition("=")
        result[column] = typed_time(column, body.get(key or column))
    return result


def without(details, *keys):
    return {key: value for key, value in details.items() if key not in keys}


def policy_without(body, *keys):
    policy = body.get("policy")
    if isinstance(policy, dict):
        return body | {"policy": without(policy, *keys)}
    return body


def flag(body, name):
    value = body.get(name, False)
    require(type(value) is bool, "expected a typed source boolean")
    return value


def bounded_default(body, field, default=1, minimum=1, maximum=2**63 - 1):
    value = wire_integer(body.get(field, default))
    require(minimum <= value <= maximum, f"source {field} is outside its supported range")
    return value


@dataclass(frozen=True)
class Route:
    table: str
    fields: str = ""
    details: str = "details"
    scoped: bool = True


ROUTES = {
    "attachment": Route("attachments", "task_id artifact_id name mode availability sha256 size created_at"),
    "attempt": Route("attempts", "task_id session_id principal phase parent_attempt_id review_request_id manifest_id "
                     "gate return_triage_id policy_revision started_at ended_at health_progress_at"),
    "batch": Route("batches", "triage_id phase policy_revision triage_revision digest created_at"),
    "cleanup_preview": Route("cleanup_previews", "preview_id=cleanup_preview_id task_id task_revision settings_revision "
                             "plan_fingerprint created_at applied_job_id"),
    "conversation": Route("conversations", "created_at"),
    "delivery": Route("deliveries", "message_id recipient_session_id recipient_attempt_id recipient_role push_state "
                      "hook_state created_at updated_at acknowledged_at provider_effect_id deduplication_ref"),
    "direction_disposition": Route("direction_dispositions", "task_id direction_id=message_id attempt_id disposition actor created_at"),
    "finding": Route("findings", "task_id gate severity state first_review_id latest_resolution_id created_at"),
    "handoff": Route("handoffs", "task_id target_session_id target_domain accepted_attempt_id state created_at"),
    "import_record": Route("import_records", "import_receipt_id source_namespace source_family source_id source_digest"),
    "manifest": Route("manifests", "task_id attempt_id digest acceptance_revision policy_revision created_at"),
    "message": Route("messages", "task_id triage_id epic_id reply_to conversation_id author kind audience body created_at"),
    "profile": Route("internal_receipts", scoped=False),
    "project": Route("projects", "name key_prefix policy_revision taxonomy_revision settings_revision context_revision "
                     "next_ticket_number=next_number next_epic_number next_triage_number created_at updated_at", scoped=False),
    "recipient_target": Route("recipient_targets", "profile_id session_id source_principal=principal source_scope=scope issued_at"),
    "relation": Route("relations", "target_task_id required state created_at"),
    "request": Route("human_requests", "task_id requester_label=requester target_attachment_id target_manifest_id "
                     "target_digest created_at updated_at"),
    "review": Route("reviews", "task_id review_request_id manifest_id gate verdict created_at supersedes_verdict_id"),
    "review_request": Route("review_requests", "task_id manifest_id gate state prior_request_id created_at closed_at"),
    "session": Route("sessions", "provider native_installation=installation native_conversation_id native_subagent_id "
                     "last_seen ended_at", scoped=False),
    "status": Route("statuses", "name category color sort_order updated_at", details=""),
    "storage_hold": Route("storage_holds", "kind attachment_id"),
    "tag": Route("tags", "name color sort_order", details=""),
}

WORKFLOW = {
    "batch_claim": ("batch_id", "principal", "created_at"),
    "batch_disposition": ("batch_id", "principal", "created_at"),
    "checkpoint": ("attempt_id", "principal", "created_at"),
    "delegation": ("attempt_id", "principal", "created_at"),
    "finding_resolution": ("finding_id", "principal", "created_at"),
    "import_receipt": ("", "principal", "created_at"),
    "native_closure": ("session_id", "principal", "observed_at"),
    "ordinary_mention_plan": ("", "principal", "created_at"),
    "policy_proposal": ("", "principal", "created_at"),
    "source_capture": ("attempt_id", "principal", "captured_at"),
    "source_execution": ("attempt_id", "principal", "created_at"),
    "task_alias": ("", "principal", "created_at"),
    "task_session": ("session_id", "principal", "created_at"),
}
REVISIONS = {"policy_revision", "project_context_revision", "taxonomy_revision"}
MEDIA = set("""
media_bulk_chunk media_bulk_operation media_candidate media_context_attention media_context_reconciliation
media_intake media_intake_chunk media_intake_plan media_intake_row media_item media_item_target
media_owner_decision media_review_context media_review_type media_review_type_revision media_rework_link
media_round media_round_manifest media_suggestion
""".split())
SPECIAL = {"group", "task", "triage_membership_exit", "triage_membership_interval", "storage_job", "cleanup_job"}
FAMILIES = set(ROUTES) | set(WORKFLOW) | REVISIONS | MEDIA | SPECIAL


def source_row(route, ident, project, revision, order, data):
    row = {"id": ident, "revision": revision} | pick(data, route.fields)
    if route.scoped:
        row["project_id"] = project
    if order is not None:
        row["storage_order"] = int(order)
    if route.details:
        row["_body"] = JsonBody(data)
    return row


def author_kind(label):
    if label in {"human_ui", "owner"}:
        return "owner"
    if label in {"system", "service"}:
        return "system"
    return "historical"


def origin(value, default=None):
    return "legacy_human" if value in {"human_ui", "owner_verified"} else value or default


def delivery_outcome(data):
    if data.get("state") == "acknowledged" and data.get("acknowledged_at") is not None:
        return "acknowledged"
    outcome = data.get("external_outcome")
    if outcome == "delivered" and (data.get("provider_effect_id") is not None or data.get("delivered_at") is not None):
        return outcome
    if outcome == "definitively_refused" and data.get("definitive_no_effect") is True:
        return outcome
    if outcome == "never_dispatched" and data.get("dispatch_admitted") is False:
        return outcome
    return "unknown"


def transformed(route, data, row):
    """Projection-local derivations that do not need other source rows."""
    table = route.table
    if table == "attachments":
        row.update(keep_original=flag(data, "keep_original"), unlinked=flag(data, "unlinked"),
                   _body=JsonBody(without(data, "path", "preview_path")))
    elif table == "messages":
        kind = data.get("kind", "note")
        require(type(kind) is str, "invalid source message kind")
        row.update(author_kind=author_kind(data.get("author")), origin=origin(data.get("origin"), "legacy_other"),
                   kind=kind, effective_audience=data.get("audience") or "all", requires_action=flag(data, "requires_action"),
                   pickup_pending=flag(data, "pickup_pending"))
    elif table in {"attempts", "deliveries"}:
        state = data.get("state")
        row["state"] = ("fenced" if state == "active" else state) if table == "attempts" else "quarantined"
        if table == "deliveries":
            row["external_outcome"] = delivery_outcome(data)
    elif table in {"statuses", "tags"}:
        row.update(retired=flag(data, "retired"),
                   sort_order=bounded_default(data, "sort_order", 0, -(2**63)))
    elif table == "cleanup_previews":
        created = data.get("created_at")
        expires = data.get("expires_at")
        if created is not None:
            cap = datetime.fromisoformat(time(created)) + timedelta(days=1)
            expires = min(cap, datetime.fromisoformat(time(expires))) if expires is not None else cap
        row["expires_at"] = time(expires.isoformat() if isinstance(expires, datetime) else expires)
    elif table in {"recipient_targets", "storage_holds"}:
        row["expires_at"] = legacy_expiry(data.get("expires_at"))
        if table == "storage_holds":
            row["state"] = "expired" if data.get("kind") == "reader" else data.get("state", "active")
    elif table == "conversations":
        row["owner_participant"] = flag(data, "owner_participant")
    elif table == "relations":
        row.update(source_task_id=data.get("source_task_id") or data.get("task_id"),
                   relation=data.get("relation") or data.get("kind"), state=data.get("state", "active"))
        require(type(row["state"]) is str, "invalid source relation state")
    elif table == "handoffs":
        row["from_attempt_id"] = data.get("from_attempt_id") or data.get("attempt_id")
    elif table == "projects":
        project_fields(data, row)
    return row


def project_fields(data, row):
    cleanup = data.get("ticket_cleanup", {"closed_days": 15, "closed_purge_enabled": True,
                                          "done_evidence_enabled": True})
    require(isinstance(cleanup, dict) and {"closed_days", "closed_purge_enabled", "done_evidence_enabled"} == cleanup.keys(),
            "invalid source ticket cleanup settings")
    require(type(cleanup["closed_days"]) is int, "source cleanup days are not an integer")
    policy = data.get("policy", {})
    require(isinstance(policy, dict), "invalid source policy")
    rule_changes = policy.get("agent_rule_changes", "allowed")
    require(rule_changes in ("allowed", "owner_only"), "invalid source rule change mode")
    key_prefix = data.get("key_prefix", "TASK")
    require(type(key_prefix) is str, "invalid source key prefix")
    for field in ("policy_revision", "taxonomy_revision", "settings_revision", "context_revision",
                  "next_epic_number", "next_triage_number"):
        row[field] = bounded_default(data, field)
    row.update(archived=flag(data, "archived"), key_prefix=key_prefix,
               agent_rule_changes=rule_changes, next_ticket_number=bounded_default(data, "next_number"),
               closed_days=bounded_default(cleanup, "closed_days", maximum=36500),
               closed_purge_enabled=flag(cleanup, "closed_purge_enabled"),
               done_evidence_enabled=flag(cleanup, "done_evidence_enabled"),
               _body=JsonBody(policy_without(data, "assistant_relay_grants", "coordinator_session_id")))
