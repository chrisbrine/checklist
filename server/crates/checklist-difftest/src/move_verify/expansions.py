"""Expand ordered application relationships from sealed source rows."""

from rendered_limits import JsonBody
from evidence import canonical, require
from generations import GENERATION_FIELDS, ORCHESTRATION_EVENTS
from move_limits import LIMITS
from record_contract import (MEDIA, REVISIONS, WORKFLOW, bounded_default, flag, origin, pick,
                             policy_without, time, without, wire_integer)


def expand(ledger, family, data, row):
    if family in GENERATION_FIELDS or family == "conversation":
        expand_identity(ledger, family, data, row)
    if family in WORKFLOW:
        parent, actor, _time = WORKFLOW[family]
        state = data.get("state") or data.get("disposition")
        if family == "ordinary_mention_plan":
            state = "expired"
        elif family == "delegation" and state == "offered":
            state = "fenced"
        row.update(family=family, parent_id=data.get(parent or "parent_id"), state=state, actor=row["actor"] or data.get(actor),
                   created_at=time(data.get("created_at") or data.get("observed_at") or data.get("captured_at")))
    elif family in MEDIA:
        row.update(family=family, origin=origin(data.get("origin")))
    elif family in REVISIONS:
        version = "project_revision" if family == "project_context_revision" else family
        row.update(family=family, version=data[version], _body=JsonBody(policy_without(data, "assistant_relay_grants")))
    elif family in SIMPLE:
        SIMPLE[family](ledger, data, row)


def expand_identity(ledger, family, data, row):
    project, ident = row.get("project_id"), row["id"]
    generations = ledger.generations
    if family in GENERATION_FIELDS:
        a, b = GENERATION_FIELDS[family]
        session = data.get(a)
        mapping = generations.lookup(session, data.get(b), None)
    if family == "session":
        frontier = generations.frontier(ident)
        row.update(authorization_generation=frontier, state="fenced",
                   _body=JsonBody(data | {"legacy_authorization_frontier": frontier}))
        projects = data.get("project_ids")
        if not isinstance(projects, list):
            projects = [data["project_id"]] if data.get("project_id") else []
        for ordinal, workspace in enumerate(projects):
            ledger.row("session_projects", family, {"project_id": workspace, "session_id": ident,
                       "inbox_ordinal": ordinal, "generation": frontier, "status": "fenced"})
    elif family == "attempt":
        row["authorization_generation"] = (mapping or 1) if session is not None else None
        for index, scope in enumerate(data.get("scopes") or []):
            if scope["kind"] == "file":
                ledger.row("historical_file_scopes", family,
                           {"project_id": project, "attempt_id": ident, "ordinal": index,
                            "canonical_path": scope.get("canonical_path"), "declared_path": scope.get("declared_path"),
                            "permission": scope.get("permission") or scope.get("access")})
    elif family == "conversation":
        for participant in data.get("participant_session_ids") or []:
            require(participant in generations.sessions, "conversation participant has no captured session")
            source = (data.get("participant_generations") or {}).get(participant)
            ledger.row("conversation_participants", family, {"project_id": project, "conversation_id": ident,
                       "session_id": participant, "generation": generations.lookup(participant, source, None)})
    elif family == "delivery":
        row["recipient_generation"] = mapping or 1
    elif family == "handoff":
        row["target_generation"] = mapping
        if row["state"] == "offered":
            row["state"] = "fenced"
    elif family == "request":
        expand_request(ledger, data, row)


def expand_request(ledger, data, row):
    kind, session, generation = ledger.generations.requester(data)
    target_digest = data.get("target_sha256")
    if target_digest is not None:
        row["target_digest"] = target_digest
    state = data.get("state", "pending")
    require(type(state) is str and 0 < len(state.encode()) <= LIMITS["entity_id_bytes"] and "\x00" not in state,
            "invalid source request state")
    row.update(requester_kind=kind, requester_session_id=session, requester_generation=generation,
               form_revision=bounded_default(data, "form_revision"), blocking=flag(data, "blocking"),
               state=state, owner_snoozed=flag(data, "owner_snoozed"),
               form=data.get("form", {"questions": data.get("questions"), "file_requests": data.get("file_requests")}))
    for response in data.get("responses") or []:
        if response.get("origin") in {"legacy_human", "owner_verified", "human_ui"}:
            ledger.request_answers[(row["project_id"], row["id"], response["id"])] = {
                "task_id": row["task_id"], "form_revision": bounded_default(response, "form_revision"),
                "created_at": time(response.get("created_at")),
            }
        ledger.row("request_responses", "request",
                   {"project_id": row["project_id"], "request_id": row["id"], "id": response["id"],
                    "revision": bounded_default(response, "revision"),
                    "form_revision": bounded_default(response, "form_revision"),
                    "origin": "legacy_human" if response.get("origin") in {"legacy_human", "owner_verified", "human_ui"}
                    else "legacy_other", "created_at": time(response.get("created_at")), "proof_id": None,
                    "_body": JsonBody(response)})


def group(ledger, data, row):
    row["archived"] = flag(data, "archived")
    if data["kind"] == "triage":
        row["_body"] = JsonBody(without(data, "orchestrator"))
        scope = row["project_id"], row["id"]
        ledger.triages.add(scope)
        for snapshot in data.get("orchestration_history") or []:
            remember_orchestration(ledger, scope, snapshot, priority=1)
        remember_orchestration(ledger, scope, data.get("orchestration"), priority=2)


def remember_event(ledger, seq, body):
    prefix = "triage_orchestration_"
    kind = body["kind"]
    if kind.startswith(prefix) and kind[len(prefix):] in ORCHESTRATION_EVENTS:
        scope = body["project_id"], body["entity_id"]
        remember_orchestration(ledger, scope, body["data"].get("orchestration"), priority=0, seq=seq)


def remember_orchestration(ledger, scope, snapshot, *, priority, seq=0):
    if not isinstance(snapshot, dict):
        return
    key = (*scope, snapshot["id"])
    rank = (snapshot.get("revision") or 0, priority, seq)
    previous = ledger.orchestrations.get(key)
    if previous is None or rank > previous[0]:
        ledger.orchestrations[key] = (rank, snapshot)


def finish_orchestrations(ledger):
    for (project, triage, ident), (_rank, record) in ledger.orchestrations.items():
        if (project, triage) not in ledger.triages:
            continue
        ended = record.get("finished_at")
        session = record["session_id"]
        ledger.row("triage_orchestrations", "group",
                   {"project_id": project, "triage_id": triage, "id": ident, "revision": record.get("revision") or 1,
                    "session_id": session, "state": record["state"] if ended else "fenced",
                    "authorization_generation": ledger.generations.lookup(session, record.get("session_authorization_generation")),
                    "started_at": time(record.get("started_at")), "ended_at": time(ended or ledger.bundle.manifest["captured_at"]),
                    "prior_id": record.get("previous_orchestration_id"), "_body": JsonBody(record)})


def _ticket_default(data, field, default, purged):
    value = data.get(field)
    if purged:
        return value if type(value) is str else None
    resolved = default if value is None else value
    require(type(resolved) is str, f"invalid source ticket {field}")
    return resolved


def ticket(ledger, data, row):
    planned = data.get("planned_assignee")
    kind = planned.get("kind") if isinstance(planned, dict) else planned
    session = planned.get("session_id") if isinstance(planned, dict) and kind == "agent" else None
    owner = kind in {"human", "owner"} if isinstance(planned, dict) else planned == "human"
    row.update(assigned_session_id=session, assigned_owner=owner, active_attempt_id=None,
               archived=flag(data, "archived"), trashed=flag(data, "trashed"), purged=flag(data, "purged"),
               _body=JsonBody(without(data, "active_attempt_id")))
    if row["purged"]:
        row["readiness"] = data["readiness"] if type(data.get("readiness")) is str else None
    else:
        row["readiness"] = data.get("readiness", "draft")
        require(type(row["readiness"]) is str, "invalid source ticket readiness")
    row["kind"] = _ticket_default(data, "kind", "work", row["purged"])
    row["priority"] = _ticket_default(data, "priority", "normal", row["purged"])
    for tag in data.get("tag_ids") or []:
        ledger.row("ticket_tags", "task", {"project_id": row["project_id"], "ticket_id": row["id"], "tag_id": tag})


def attachment(ledger, _data, row):
    missing = ledger.attachment_loss(row["project_id"], row["id"])
    if missing and row["mode"] == "managed" and row["availability"] == "available":
        row["availability"] = "cleaned" if missing == "cleaned" else "unavailable"


def membership(ledger, data, row):
    exit_ = ledger.exits.pop(row["id"], None)
    row.update(exited_at=time(exit_.get("exited_at")) if exit_ else None,
               exit_id=exit_.get("id") if exit_ else None, exit_reason=exit_.get("reason") if exit_ else None,
               _body=JsonBody({"interval": data, "exit": exit_}))


def batch(ledger, data, row):
    for index, member in enumerate(data.get("members") or []):
        ledger.row("batch_members", "batch",
                   {"project_id": row["project_id"], "batch_id": row["id"], "ordinal": index,
                    "task_id": member["task_id"], "expected_revision": member["task_revision"],
                    "_body": JsonBody(member)})


def manifest(ledger, data, row):
    for index, item in enumerate(data.get("contributors") or []):
        ledger.row("manifest_contributors", "manifest",
                   {"project_id": row["project_id"], "manifest_id": row["id"], "ordinal": index,
                    "_body": JsonBody(item)} | pick(item, "principal session_id execution_domain"))


def hold(ledger, data, row):
    if data.get("kind") == "reader" and row["attachment_id"] is not None:
        key = canonical([row["project_id"], row["attachment_id"]]).decode()
        if ledger.db.execute("SELECT 1 FROM expected WHERE kind='attachments' AND key=?", (key,)).fetchone() is None:
            row["attachment_id"] = None
    link = ledger.original_objects.get((row["project_id"], data.get("attachment_id")))
    object_id = None
    if (link and data.get("task_id") in (None, link[2]) and data.get("sha256") in (None, link[8])
            and (data.get("size") is None or wire_integer(data["size"]) == wire_integer(link[7]))):
        object_id = link[0]
    owner = data.get("owner_id")
    row.update(owner_reference_id=owner if owner is not None else data.get("owner_reference_id"),
               state="expired" if data.get("kind") == "reader" else data.get("state") or "active",
               object_id=object_id)
    if object_id is not None and row["state"] == "active":
        ledger.held_objects.add(object_id)


def profile(_ledger, _data, row):
    row["family"] = "legacy_profile"


def review(_ledger, data, row):
    row["actor"] = data.get("actor") or data.get("reviewer")


def recipient(_ledger, data, row):
    row.update(generation=1, _body=JsonBody(data | {"quarantined": True}))


SIMPLE = {
    "attachment": attachment, "group": group, "task": ticket, "triage_membership_interval": membership,
    "batch": batch, "manifest": manifest, "storage_hold": hold, "review": review, "profile": profile,
    "recipient_target": recipient,
}
