"""Check imported command lineage, retained errors, and historical owner metadata."""

from datetime import datetime, timedelta
import re
from uuid import UUID

from capture import uuid_text
from rendered_limits import JsonBody
from evidence import Refusal, canonical, decode, exact, require, sha
from move_limits import LIMITS
from record_contract import time, wire_integer

TYPED = {"OPERATION_INTERRUPTED", "OPERATION_RESTORED"}
PROTECTION = {"operation_id", "manifest_sha256", "source_fingerprint", "target_migration_checksum",
              "protected", "prepared_online"}


def operation_id(principal, key):
    return str(UUID(hex=sha((principal + "\0" + key).encode())[:32]))


def error_digest(digest):
    return sha(("operation-error:" + digest).encode())


def check_source_error_binding(db, principal, slot, digest, result):
    reported = result.get("command_id")
    if reported is None or reported == slot:
        return
    require(isinstance(reported, str) and isinstance(principal, str), "SQLite saved command identity differs")
    uuid_text(reported)
    ident = operation_id(principal, reported)
    row = db.execute("SELECT value FROM metadata WHERE key=?", ("command-operation:" + ident,)).fetchone()
    operation = decode(row[0]) if row else None
    require(isinstance(operation, dict) and operation.get("command_id") == reported
            and operation.get("principal") == principal and operation.get("operation_id") == ident,
            "SQLite saved command identity lacks operation proof")
    check_private_error(operation, slot, digest, result)


def check_private_error(operation, slot, digest, result):
    original_digest = operation.get("digest")
    require(isinstance(original_digest, str) and re.fullmatch(r"[0-9a-f]{64}", original_digest)
            and slot == operation.get("error_result_command_id")
            and slot == operation_id(operation["principal"], "error:" + operation["operation_id"])
            and digest == error_digest(original_digest),
            "SQLite private operation error slot differs")
    require(isinstance(result, dict) and result.get("attachment_read_expired") is not True,
            "SQLite private operation error result differs")
    reported = result.get("command_id")
    if result.get("pruned") is True and "data" not in result:
        require(reported in (None, operation["command_id"]), "SQLite private operation error result differs")
    else:
        error = result.get("error")
        code = error.get("code") if isinstance(error, dict) else None
        require(reported == operation["command_id"] and isinstance(code, str)
                and 0 < len(code.encode()) <= LIMITS["entity_id_bytes"] and "\0" not in code,
                "SQLite private operation error result differs")


def check_source_error_slot(db, key, operation):
    if "error_result_command_id" not in operation:
        return
    principal, command = operation.get("principal"), operation.get("command_id")
    require(isinstance(principal, str) and isinstance(command, str)
            and key == "command-operation:" + operation_id(principal, command),
            "SQLite operation identity differs")
    uuid_text(command)
    ident = key.removeprefix("command-operation:")
    slot = operation_id(principal, "error:" + ident)
    require(operation.get("operation_id") == ident and operation["error_result_command_id"] == slot,
            "SQLite private operation error slot differs")
    saved = db.execute("SELECT digest,result FROM commands WHERE principal=? AND command_id=?",
                       (principal, slot)).fetchone()
    if saved is not None:
        observed = saved[0].decode("utf-8") if isinstance(saved[0], bytes) else saved[0]
        check_private_error(operation, slot, observed, decode(saved[1]))


def source_operation_evidence(db, key, value, incarnation):
    from streams import command_projection

    ident = key.removeprefix("command-operation:")
    principal, command, digest = (value[name] for name in ("principal", "command_id", "digest"))
    method, observed = value["method"], value["incarnation"]
    project = value.get("project_id")
    require(ident == operation_id(principal, command) == value["operation_id"],
            "SQLite operation identity differs")
    check_source_error_slot(db, key, value)
    source = db.execute("SELECT digest,result FROM commands WHERE principal=? AND command_id=?",
                        (principal, command)).fetchone()
    context = {"principal": principal, "command_id": command, "intent_digest": digest,
               "method": method, "project_id": project}
    if source is None:
        return {"command_anchor": context | {"operation_id": ident, "source_incarnation": observed,
                                              "semantic_commit": False}}
    if source[0] != digest or not equal_uuid(observed, incarnation) or method != "backup_create" or value["state"] != "failed":
        return {}
    witness = source_backup_witness(db, principal, command, project, incarnation)
    if not witness:
        return {}
    event_id, backup, manifest = witness
    receipt = decode(source[1])
    require(isinstance(receipt, dict), "invalid SQLite backup command result")
    terminal = receipt.get("pruned") is True and "data" not in receipt
    body = receipt.get("data", receipt)
    if not terminal and not (receipt.get("command_id") == command and "error" not in receipt
                             and isinstance(body, dict) and body.get("status") == "complete"
                             and body.get("format") == "checklist-store-snapshot"
                             and body.get("operation_id") == backup and body.get("manifest_sha256") == manifest):
        return {}
    _state, base, result = command_projection(receipt)
    return {"backup_commit_proof": context | {
        "source_incarnation": uuid_text(incarnation), "semantic_commit": True,
        "command_disposition": base, "backup_id": backup, "manifest_sha256": manifest,
        "event_id": event_id, "receipt": result,
    }}


def equal_uuid(left, right):
    try:
        return exact(uuid_text(left), uuid_text(right))
    except Refusal:
        return False


def source_backup_witness(db, principal, command, project, incarnation):
    rows = db.execute("""SELECT id,data FROM events WHERE project_id IS ? AND kind='backup_created' AND actor=?
                         AND CASE WHEN json_valid(data) THEN json_extract(data,'$.command_id')=? ELSE 0 END LIMIT 2""",
                      (project, principal, command)).fetchall()
    if len(rows) != 1:
        return None
    event, raw = rows[0]
    body = decode(raw)
    backup, manifest = body.get("operation_id"), body.get("manifest_sha256")
    if not equal_uuid(backup, backup) or not isinstance(manifest, str) or len(manifest) != 64 or any(
        ch not in "0123456789abcdef" for ch in manifest
    ):
        return None
    row = db.execute("SELECT value FROM metadata WHERE key=?", ("backup-generation:" + backup,)).fetchone()
    if row is not None:
        generation = decode(row[0])
        if (generation.get("operation_id") == backup and generation.get("manifest_sha256") == manifest
            and generation.get("state") == "complete" and ("incarnation" not in generation
                 or equal_uuid(generation["incarnation"], incarnation))):
            return event, backup, manifest
    return None


def command_defaults(source, ident, digest, state):
    return {"principal": source["principal"], "command_id": ident, "method": source["method"],
            "project_id": source.get("project_id"), "legacy_digest": digest,
            "incarnation": uuid_text(source["incarnation"]), "state": state,
            "outcome_code": None, "semantic_committed": False, "_body": JsonBody(None),
            "receipt_kind": "command", "replay_until": None}


def anchor(ledger, source, body, created, terminal):
    command = source["command_id"]
    row = command_defaults(source, command, source["digest"], "accepted")
    proof = body["command_anchor"]
    require(all(exact(proof[name], client) for name, client in (
        ("principal", row["principal"]), ("command_id", command), ("intent_digest", row["legacy_digest"]),
        ("method", row["method"]), ("operation_id", source["operation_id"]), ("project_id", row["project_id"]),
        ("semantic_commit", False))) and uuid_text(proof["source_incarnation"]) == row["incarnation"],
        "typed command parent proof differs")
    row.update(admitted_at=created, terminal_at=terminal)
    ledger.row("legacy_command_ids", "commands", {"command_id": uuid_text(command)}, identical=True)
    return row


def prove_commit(ledger, operation, proof, parent):
    store = ledger.bundle.manifest["source_incarnation"]
    if proof is None:
        return (operation["state"] == "succeeded" and exact(uuid_text(operation["incarnation"]), store)
                and parent["semantic_committed"] and parent["state"] in {"succeeded", "expired"})
    expected_fields = {"source_incarnation": store, "method": "backup_create", "semantic_commit": True,
                       "principal": operation["principal"], "command_id": operation["command_id"],
                       "intent_digest": operation["digest"], "project_id": operation.get("project_id")}
    require(operation["method"] == "backup_create" and operation["state"] == "failed"
            and exact(uuid_text(operation["incarnation"]), store) and parent["incarnation"] == store
            and all(exact(proof[field], value) for field, value in expected_fields.items()),
            "historical backup commit proof belongs to different intent")
    evidence = ledger.backup_events.get(proof["event_id"])
    generation = ledger.backup_generations.get(proof["backup_id"])
    require(evidence is not None and generation is not None, "backup commit event or generation is absent")
    payload = evidence["data"]
    check = (payload["command_id"], payload["operation_id"], payload["manifest_sha256"])
    require(check == (operation["command_id"], proof["backup_id"], proof["manifest_sha256"])
            and evidence["actor"] == operation["principal"] and evidence["project_id"] == operation.get("project_id")
            and generation["manifest_sha256"] == proof["manifest_sha256"] and generation["state"] == "complete"
            and exact(uuid_text(generation.get("incarnation") or store), store), "backup commit evidence differs")
    if parent["state"] == "expired":
        require(proof["command_disposition"] == "tombstoned" and proof["receipt"]["pruned"] is True,
                "retired backup commit proof differs")
    else:
        require(parent["state"] == "succeeded" and parent["_body"] == sha(canonical(proof["receipt"])),
                "retained backup result differs")
    return True


def interruption(source, successful):
    if successful:
        return "succeeded", None, False
    state = source["state"]
    unknown = source.get("outcome_unknown") is True
    if state in {"queued", "running"}:
        return "failed", "OPERATION_RESTORED", unknown or state == "running"
    require(state == "failed", "operation terminal success lacks proof")
    code = (source.get("error") or {}).get("code")
    return "failed", code if code in TYPED else None, unknown


def error_slot(ledger, operation):
    slot = operation.get("error_result_command_id")
    if not slot:
        return None
    principal, ident = operation["principal"], operation["operation_id"]
    require(slot == operation_id(principal, "error:" + ident), "private error identity differs")
    digest = error_digest(operation["digest"])
    stored = ledger.pop_command(principal, slot)
    linked = stored or command_defaults(operation, slot, digest, "expired")
    require(linked["legacy_digest"] == digest and linked["state"] in {"failed", "expired"}
            and linked["project_id"] in (None, operation.get("project_id")),
            "private error digest or disposition differs")
    linked.update(receipt_kind="operation_error", method=operation["method"], project_id=operation.get("project_id"),
                  incarnation=uuid_text(operation["incarnation"]), semantic_committed=False)
    if operation.get("error_expires_at"):
        linked["replay_until"] = time(operation["error_expires_at"])
    ledger.row("commands", "operations", linked)
    ledger.row("legacy_command_ids", "commands", {"command_id": uuid_text(slot)}, identical=True)
    return slot


def operation_row(ledger, key, body):
    source = body["value"]
    principal, command = source["principal"], source["command_id"]
    ident = operation_id(principal, command)
    require(key == "command-operation:" + ident and source["operation_id"] == ident, "operation identity differs")
    captured = ledger.bundle.manifest["captured_at"]
    finished = source.get("finished_at")
    created, terminal = time(source.get("created_at") or finished or captured), time(finished)
    parent = ledger.pop_command(principal, command) or anchor(ledger, source, body, created, terminal)
    require(parent["legacy_digest"] == source["digest"] and parent["project_id"] in (None, source.get("project_id"))
            and parent["method"] in (None, source["method"]), "operation's command parent differs")
    committed = prove_commit(ledger, source, body.get("backup_commit_proof"), parent)
    # An expired attachment reply records retirement without proving a semantic commit.
    retired_read = (source["state"] == "succeeded" and source["method"] == "attachment_read"
                    and uuid_text(source["incarnation"]) == ledger.bundle.manifest["source_incarnation"]
                    and parent["state"] == "expired" and not parent["semantic_committed"])
    state, code, unknown = interruption(source, committed or retired_read)
    slot = error_slot(ledger, source)
    require(state != "failed" or code is not None or slot is not None, "operation has no retained interruption")
    update_operation_parent(ledger, source, parent, committed)
    finished = terminal or time(captured)
    deadline = interruption_deadline(source, code, terminal)
    store_scope = source.get("purge_uses_store_epoch") is True or not source.get("project_id")
    ledger.row("operations", "operations",
               {"id": ident, "revision": 1, "principal": principal, "command_id": command,
                "project_id": source.get("project_id"), "method": source["method"], "incarnation": uuid_text(source["incarnation"]),
                "legacy_intent_digest": source["digest"], "state": state, "outcome_unknown": unknown, "error_command_id": slot,
                "interruption_code": code, "interruption_replay_until": deadline, "removal_scope": "store" if store_scope else "project",
                "recoverable": False, "grant_generation": None, "created_at": created,
                "started_at": time(source.get("started_at")), "terminal_at": finished})


def interruption_deadline(source, code, terminal):
    if code is None:
        return None
    proved = time(source.get("error_expires_at"))
    if proved is not None:
        return proved
    if terminal is None:
        return "infinity"
    return time((datetime.fromisoformat(terminal) + timedelta(days=30)).isoformat())


def update_operation_parent(ledger, source, parent, committed):
    parent.update(method=source["method"], project_id=source.get("project_id"), incarnation=uuid_text(source["incarnation"]))
    if parent["state"] == "expired":
        parent["semantic_committed"] = committed
    if source.get("result_expires_at"):
        parent["replay_until"] = time(source["result_expires_at"])
    ledger.row("commands", "commands", parent)


def save_history(ledger, family, body, at=None, actor=None):
    ident = f"{family}:{ledger.bundle.manifest['source_incarnation']}"
    ledger.row("workflow_records", family,
               {"id": ident, "family": family, "revision": 1, "state": "historical", "project_id": None,
                "task_id": None, "parent_id": None, "created_at": time(at), "actor": actor,
                "_body": JsonBody(body)})


def protection(value):
    return {key: item for key, item in value.items() if key in PROTECTION} if value is not None else None


RETENTION_INPUTS = ("backup-retention-settings", "preupgrade_snapshot", "backup-protected-history")


def retention_data(source, current, earlier):
    source = source or {}
    return {"newest_count": wire_integer(source.get("newest_count", 5)),
            "daily_days": wire_integer(source.get("daily_days", 7)),
            "daily_timezone": "UTC", "automatic_prune": source.get("automatic_prune"),
            "owner_confirmed": source.get("owner_confirmed"), "owner_confirmation": source.get("owner_confirmation"),
            "pins": [{"manifest_sha256": pin["manifest_sha256"]} for pin in source.get("pins", [])],
            "upgrade_protection": {"current": protection(current),
                                   "historical": [protection(row) for row in earlier or []]}}


def retention(ledger, rows):
    if not any(key in rows for key in RETENTION_INPUTS):
        return
    source, current, earlier = (rows.get(key, {}).get("value") for key in RETENTION_INPUTS)
    confirmation = (source or {}).get("owner_confirmation") or {}
    save_history(ledger, "legacy_backup_retention", retention_data(source, current, earlier),
                 confirmation.get("confirmed_at"), confirmation.get("principal"))


def designation(ledger, source):
    revision = wire_integer(source["revision"])
    confirmed, revoked = (wire_integer(source[key]) if source.get(key) is not None else None
                          for key in ("confirmationSequence", "lastRevocationSequence"))
    ledger.row("orchestrator_head", "orchestrator_head",
               {"singleton": True, "revision": revision, "grant_id": uuid_text(source["grantID"]),
                "confirmation_seq": confirmed, "last_revocation_seq": revoked, "current_designation_id": None})
    registration = source.get("registration") or {}
    session = registration.get("sessionID")
    home = registration.get("projectID") or ledger.session_scopes.get(session)
    answer = designation_answer(ledger, confirmed, session, revision)
    history = {"source_incarnation": source["incarnation"], "home_project_id": home,
               "registration": source.get("registration"), "owner_answer": answer}
    save_history(ledger, "legacy_orchestrator_designation", history)


def designation_answer(ledger, confirmed, session, revision):
    event = ledger.human_answers.get(confirmed)
    if event is None or not event["actor"].endswith(":owner"):
        return None
    payload, project = event["data"], event["project_id"]
    request, response = payload.get("request_id"), payload.get("response_id")
    saved = ledger.request_answers.get((project, request, response))
    applied = ledger.designation_answers.get((project, request, response, session, revision))
    if saved is None or applied is None or payload.get("complete") is not True:
        return None
    if event["entity_id"] != saved["task_id"] or not exact(payload.get("form_revision"), saved["form_revision"]):
        return None
    answer = applied.get("owner_confirmation") or {}
    at = answer.get("answered_at") or saved["created_at"].replace(".000000", "")
    return {"project_id": project, "request_id": request, "response_id": response,
            "text": answer.get("answer_text"), "answered_at": at}


def finish_operations(ledger):
    rows = ledger.metadata_rows
    retention(ledger, rows)
    if "restore_receipt" in rows:
        source = rows["restore_receipt"]["value"]
        save_history(ledger, "legacy_application_restore", source, source.get("restored_at"), source.get("principal"))
    if "checklist-orchestrator-designation" in rows:
        designation(ledger, rows["checklist-orchestrator-designation"]["value"])
    for key, body in rows.items():
        if key.startswith("command-operation:"):
            operation_row(ledger, key, body)
