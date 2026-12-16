"""Reconstruct cleanup order, deletion reply, and historical backup rows."""

from datetime import datetime, timedelta, timezone

from rendered_limits import JsonBody
from evidence import exact, require
from record_contract import Route, pick, source_row, time, wire_integer


JOB = Route("storage_jobs", "task_id cause kind parent_principal parent_command_id created_at updated_at completed_at")
JOB_SUMMARY = "selected_bytes retained_bytes cleared_bytes item_count processed_count last_error_code"
TERMINAL = {"complete", "completed", "canceled", "cancelled", "failed", "retired", "trash_complete", "finalized", "suspended"}
# Job kinds whose items the storage-job reference match leaves out (migration 070223).
UNMATCHED_JOB_KINDS = {"ticket_object_delete", "ticket_cleanup_pass"}
HISTORY = {"backup-retention-settings", "backup-protected-history", "preupgrade_snapshot",
           "restore_receipt", "checklist-orchestrator-designation", "command-operation:"}


def record_history(ledger, family, line):
    ident = line["key"][0]
    body = line["body"]["data"]
    if family == "triage_membership_exit":
        interval = body["membership_id"]
        require(interval not in ledger.exits, "duplicate membership exit")
        ledger.exits[interval] = body
    elif body.get("cause") == "media_round_delete":
        ledger.deletions[ident] = line
    elif body.get("cause") == "descriptor_page":
        ledger.pages[ident] = line["body"]
    elif body.get("kind") != "archive_cleanup_cursor" or family == "cleanup_job":
        ledger.job_rows.append((family, line))


def plain_job(ledger, family, line):
    ident = line["key"][0]
    body = line["body"]
    data = body["data"]
    row = source_row(JOB, ident, body["project_id"], wire_integer(line["revision"]), None, data)
    row.update(state=data["state"] if data["state"] in TERMINAL else "quarantined",
               summary=job_summary(data), **cleanup_history(ledger, ident))
    row.update(pick(data, JOB_SUMMARY))
    if family == "cleanup_job":
        archive_job(data, row)
        if data.get("plan_sha256") is not None:
            scope = archive_plan_scope(body["project_id"], data, "preview_id", "plan_sha256")
            ledger.cleanup_applied[scope].append(ident)
    if data.get("descriptor_page_generation") is not None:
        row.update(descriptor_page_generation=data["descriptor_page_generation"], item_count=data["descriptor_count"])
        for offset, objects, initial in descriptor_groups(ledger, ident, body["project_id"], data):
            require(initial is None, "non-media descriptor page with a media reply")
            for index, value in enumerate(objects):
                item(ledger, family, row, "objects", offset + index, value)
    else:
        for ordinal, value in enumerate(data.get("objects") or []):
            item(ledger, family, row, "objects", ordinal, value)
    ledger.row("storage_jobs", family, row)
    ledger.cleanup_receipt_scopes[ident] = body["project_id"]
    section = "originals" if family == "cleanup_job" else "items"
    for ordinal, value in enumerate(data.get("items") or []):
        item(ledger, family, row, section, ordinal, value)


def job_summary(data):
    summary = data.get("summary")
    return {} if summary is None else summary


def archive_job(data, row):
    details = dict(data)
    if "preview_id" in data:
        details["cleanup_preview_id"] = data["preview_id"]
    if data.get("not_before_ms") is not None:
        deadline = archive_time(data["not_before_ms"]).isoformat().removesuffix("+00:00")
        if "." in deadline:
            deadline = deadline.rstrip("0").rstrip(".")
        details["not_before"] = deadline + "Z"
    if row["created_at"] is None and data.get("enqueued_at_ms") is not None:
        row["created_at"] = time(archive_time(data["enqueued_at_ms"]).isoformat())
    items = [(item["state"], wire_integer(descriptor_size(item))) for item in data["items"]]
    totals = {"selected_bytes": sum(size for _, size in items),
              "retained_bytes": sum(size for state, size in items if state in {"held", "suspended"}),
              "cleared_bytes": sum(size for state, size in items if state == "removed"),
              "item_count": len(items),
              "processed_count": sum(state in {"removed", "canceled", "already_missing"} for state, _ in items)}
    row.update({field: total for field, total in totals.items() if row[field] is None})
    row.update(kind="archive_cleanup", _body=JsonBody(details))


def archive_plan_scope(project, data, preview, digest):
    return (project, data.get("task_id"), data.get(preview), data[digest],
            wire_integer(data["task_revision"]), wire_integer(data["settings_revision"]))


def applied_cleanup_job(ledger, project, data):
    matches = []
    if data.get("cleanup_job_plan_sha256") is not None:
        scope = archive_plan_scope(project, data, "cleanup_preview_id", "cleanup_job_plan_sha256")
        matches = ledger.cleanup_applied.get(scope, [])
    claimed = data.get("applied_job_id")
    require(len(matches) <= 1 and (claimed is None or exact(matches, [claimed])), "cleanup preview apply lineage")
    return matches[0] if matches else None


def archive_time(millis):
    return datetime(1970, 1, 1, tzinfo=timezone.utc) + timedelta(milliseconds=wire_integer(millis))


def descriptor_size(body):
    return body["size"] if body.get("size") is not None else body.get("logical_bytes")


def item(ledger, family, job, section, ordinal, body, state=None):
    size = descriptor_size(body)
    projection = ledger.object_projection
    object_id = projection.cleanup(job, section, body, size, ledger.object_sources) if projection else None
    ledger.row("storage_job_items", family,
               {"job_id": job["id"], "section": section, "ordinal": ordinal, "object_id": object_id,
                "state": state if state is not None else text_or(body, "state", "status"),
                "reason": text_or(body, "reason", "failure_code"), "_body": JsonBody(body),
                "size": size, "sha256": body.get("sha256"),
                "reference_match": job["kind"] not in UNMATCHED_JOB_KINDS})


def text_or(body, field, fallback):
    value = body.get(field)
    return value if isinstance(value, str) else body.get(fallback)


def metadata_history(ledger, label, line):
    key, = line["key"]
    body = line["body"]["value"]
    if label == "backup-generation:":
        ident = key.split(":", 1)[1]
        require(body["operation_id"] == ident, "backup generation identity differs")
        ledger.backup_generations[ident] = body
        ledger.row("backup_generations", label, {"id": ident, "revision": 1, "state": "historical",
                   "pinned": body.get("pinned") is True, "cleanup_proof_order": None,
                   "_body": JsonBody(body | {"historical_backup": True})} |
                   pick(body, "completed_at manifest_sha256 applied_event_head object_count logical_bytes") |
                   {"created_at": time(body.get("created_at") or body.get("completed_at")
                                       or ledger.bundle.manifest["captured_at"])})
    elif label == "media-round-deletion-kept:":
        ledger.kept[key.removeprefix(label)] = body
    elif label == "backup-historical-catalog:":
        ledger.row("internal_receipts", label, {"id": key, "family": "legacy_backup_catalog", "revision": 1,
                   "state": "historical", "_body": JsonBody(body)})
    elif label == "storage-managed-loss:":
        ledger.managed_loss[key] = body
    elif label.startswith("ticket-cleanup-"):
        ledger.cleanup[key] = body
    elif label in HISTORY:
        ledger.metadata_rows[key] = line["body"]


def cleanup_history(ledger, ident):
    n = ledger.cleanup.get("ticket-cleanup-backup-seen:" + ident)
    return {"legacy_backup_seen_rowid": wire_integer(n) if n is not None else None,
            "legacy_copy_retry_consumed": "ticket-cleanup-copy-retry-seen:" + ident in ledger.cleanup}


def descriptor_groups(ledger, job, project, data, reply=None):
    generation = data.get("descriptor_page_generation")
    if generation is None:
        return [(0, data["objects"], (reply or {}).get("files"))]
    groups = []
    count = wire_integer(data["descriptor_count"])
    require(count >= 0 and data.get("objects") == [], "paged job descriptor count or inline objects")
    offset = 0
    while offset < count:
        page_id = f"{data['descriptor_page_prefix']}{offset:016x}"
        page = ledger.pages.get(page_id)
        require(page is not None, "missing deletion descriptor page")
        payload = page["data"]
        require(page["project_id"] == project and payload["page_parent"] == job and payload["page_generation"] == generation
                and wire_integer(payload["page_offset"]) == offset and payload["objects"], "scoped deletion page differs")
        length = len(payload["objects"])
        ledger.row("storage_job_descriptor_pages", "storage_job",
                   {"project_id": project, "job_id": job, "page_id": page_id, "page_generation": generation,
                    "first_item": offset, "item_count": length} | cleanup_history(ledger, page_id))
        groups.append((offset, payload["objects"], payload.get("media_initial_files")))
        offset += length
    require(offset == count, "deletion descriptor count differs")
    return groups


def deletion_objects(ledger, job, groups):
    initial = []
    count = 0
    for offset, objects, original in groups:
        require(original is None or len(objects) == len(original), "deletion initial file count differs")
        for index, body in enumerate(objects):
            state = body.get("state")
            state = "moved" if state in {"removed", "moved", "trashed"} else "retained" if state in {"retained", "kept"} else "held"
            item(ledger, "storage_job", job, "files", offset + index, body, state)
            if original is not None:
                first = original[index]
                require(exact(pick(first, "representation relative_path"), pick(body, "representation relative_path")),
                        "deletion first-reply scope differs")
                item(ledger, "storage_job", job, "initial_files", offset + index, first)
                initial.append(first)
            count += 1
    return count, initial


def kept_items(ledger, job, audit):
    kept = list(audit.get("kept_attachments") or [])
    count = audit.get("kept_attachment_count", len(kept))
    while len(kept) < count:
        page = ledger.kept[f"{job['id']}:{len(kept):08}"]
        require(isinstance(page, list) and page, "empty kept-attachment page")
        kept.extend(page)
    require(len(kept) == count, "kept-attachment audit length differs")
    for ordinal, item_ in enumerate(kept):
        item(ledger, "storage_job", job, "kept_attachments", ordinal, item_)
    return kept


def deletion(ledger, ident, line):
    body = line["body"]
    project, data = body["project_id"], body["data"]
    round_ = data["round_id"]
    if round_ not in ledger.scopes["media_round", project]:
        ledger.row("media_records", "derived_media_round_tombstone",
                   {"id": round_, "project_id": project, "revision": 1, "family": "media_round",
                    "state": "tombstone", "_body": JsonBody({})})
    command, reply = ledger.command_graph.pop(ident, (None, None))
    require(reply is None or (reply["project_id"], reply["round_id"]) == (project, round_),
            "media first reply belongs to another scope")
    groups = descriptor_groups(ledger, ident, project, data, reply)
    row = source_row(JOB, ident, project, wire_integer(line["revision"]), line["source_ordinal"], data)
    row["task_id"] = None
    count, initial = deletion_objects(ledger, row, groups)
    kept = kept_items(ledger, row, data["deletion"])
    audit = deletion_details(ident, data, reply)
    row.update(media_round_id=round_, state=data["state"], item_count=count,
               descriptor_page_generation=data.get("descriptor_page_generation"), _body=JsonBody(audit),
               summary=job_summary(data),
               **cleanup_history(ledger, ident))
    row.update(pick(data, JOB_SUMMARY.replace("item_count ", "")))
    ledger.row("storage_jobs", "storage_job", row)
    ledger.cleanup_receipt_scopes[ident] = project
    if command is not None:
        publish_replay(ledger, ident, command, reply, audit, initial, kept)


def deletion_details(ident, data, reply):
    return data["deletion"] | {"byte_deletion_receipt_id": ident, "legacy_first_reply": reply,
                               "legacy_graph_cleanup_state": data.get("media_graph_cleanup_state")}


def graph_deletion_reply(audit, files, kept):
    clean = {key: value for key, value in audit.items()
             if key not in {"legacy_first_reply", "legacy_graph_cleanup_state", "kept_attachment_count"}}
    return clean | {"cleanup_state": audit["legacy_graph_cleanup_state"], "files": files,
                    "kept_attachments": kept}


def publish_replay(ledger, ident, command, reply, audit, initial, kept):
    if reply.get("_media_deletion_receipt") == ident:
        require(len(initial) == wire_integer(ledger.deletions[ident]["body"]["data"].get("descriptor_count", len(initial))),
                "graph deletion first reply is incomplete")
        result = graph_deletion_reply(audit, initial, kept)
        command.update(method="media_round_delete", project_id=audit["project_id"], _body=JsonBody(result))
    ledger.row("commands", "commands", command)


def finish_history(ledger):
    for family, line in ledger.job_rows:
        plain_job(ledger, family, line)
    ledger.job_rows.clear()
    for line in ledger.cleanup_previews:
        ledger.record_ready("cleanup_preview", line)
    ledger.cleanup_previews.clear()
    for ident, line in ledger.deletions.items():
        deletion(ledger, ident, line)
    require(not ledger.command_graph, "media command reply has no scoped deletion receipt")
    project_ids = {ident for (family, _scope), ids in ledger.scopes.items() if family == "project" for ident in ids}
    for key, body in ledger.managed_loss.items():
        project, task = body.get("project_id"), body.get("task_id")
        project = project if project in project_ids else None
        task = task if project is not None and task in ledger.scopes["task", project] else None
        ledger.row("workflow_records", "storage-managed-loss:",
                   {"id": key, "family": "legacy_managed_loss", "revision": 1, "project_id": project,
                    "task_id": task, "state": "historical", "_body": JsonBody(body)})
    for project in project_ids:
        ledger.row("project_cleanup_heads", "project_cleanup",
                   {"project_id": project, "first_receipt_id": first_cleanup_receipt(ledger, project),
                    "planning": ledger.cleanup.get("ticket-cleanup-planning:" + project, {}),
                    "pass_results": ledger.cleanup.get("ticket-cleanup-pass-results:" + project, [])})
    from operation_projection import finish_operations
    finish_operations(ledger)


def first_cleanup_receipt(ledger, project):
    key = "ticket-cleanup-first:" + project
    first = ledger.cleanup.get(key)
    if first is None:
        return None
    if first in ledger.cleanup_receipt_scopes:
        require(ledger.cleanup_receipt_scopes[first] == project, "cleanup first receipt scope")
        return first
    ledger.row("internal_receipts", "ticket-cleanup-first:",
               {"id": key, "project_id": project, "family": "legacy_cleanup_first", "revision": 1,
                "state": "unresolved", "_body": JsonBody({"receipt_id": first})})
    return None
