"""Generate a type-complete fictional move for isolated destination checks."""
import hashlib
import json
from pathlib import Path
import sys
import uuid

root = Path(sys.argv[1])
case = sys.argv[2]
root.mkdir()
bundle = root / "bundle"
(bundle / "records").mkdir(parents=True)
(bundle / "managed").mkdir()
source = "00000000-0000-4000-8000-00000000007b"
fence_id = "00000000-0000-4000-8000-00000000007f"
at = "2026-12-01T20:00:00Z"
project = "fictional-project"
worker = "fictional-worker"
owner = "legacy-owner"
event_high_water = "9007199254740993"
registry = Path(__file__).parents[3] / "checklist-move-json/src/families.txt"


exact_numbers = case in {"exportable-exact-numbers", "exportable-move-bounds"}


def seal(value):
    text = json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    if exact_numbers or case == "committed-backup":
        for tag, number in EXACT_NUMBERS.items():
            text = text.replace(json.dumps(tag), number)
    return text.encode()


EXACT_NUMBERS = {
    "fixture-exact-measure": "1.2345678901234568",
    "fixture-exact-expiry": "1796155200.1234566",
    "fixture-exact-exponent": "1.2300E2",
    "fixture-review-bytes": "1.25",
    "fixture-fixed-point": "1e-300",
}


def digest(value):
    return hashlib.sha256(value).hexdigest()


def row(key, body, kind="retained", revision=None, ordinal=None, proof=None):
    return dict(key=key, body=body, disposition=kind, revision=revision,
                source_ordinal=ordinal, source_epic_payload=proof)


def record(identity, order=None, revision=1, **fields):
    return row([identity], dict(project_id=project,
                                data=dict(id=identity, project_id=project, revision=revision, **fields)),
               revision=revision, ordinal=None if order is None else str(order), proof="valid")


def command(alias, ident, result, state="retained"):
    return row([alias, ident], dict(legacy_digest=digest(ident.encode()), result=result), state)


def operation_id(alias, command):
    return str(uuid.UUID(digest(f"{alias}\0{command}".encode())[:32]))


def metadata(key, value, **evidence):
    return row([key], dict(value=value, **evidence))


def event(seq, ident, kind, payload, entity=None):
    return row([seq, ident], dict(project_id=project, entity_id=entity, actor=owner, kind=kind,
                                  occurred_at=at, data=payload), proof="valid")


status = "fictional-status"
epic = "fictional-epic"
ticket = "fictional-ticket"
attachment = "fictional-attachment"
attachment_bytes = b"7Ab fictional file bytes\n"
if case == "exportable-budget":
    attachment_bytes = b"B" * (8 * 1024 * 1024 + 1024)
file_hash = digest(attachment_bytes)
file_path = f"managed/{file_hash}"
(bundle / file_path).write_bytes(attachment_bytes)
specified = {
    "project": [record(project, -4, name="Fictional project", key_prefix="FIC",
                       next_number=2, next_epic_number=2, next_triage_number=1, policy_revision=1,
                       taxonomy_revision=1, settings_revision=1, context_revision=1)],
    "status": [record(status, 2, name="Ready", category="ready", sort_order=1)],
    "group": [record(epic, 3, key="FIC-E1", name="Fictional Epic", kind="epic")],
    "session": [record(worker, provider="codex", installation="fictional-install",
                       native_conversation_id="fictional-conversation", project_ids=[project])],
    "task": [record(ticket, 6, key="FIC-1", title="Fictional ticket",
                    epic_id=epic, status_id=status, readiness="ready")],
    "message": [record("fictional-message", 7, task_id=ticket, author="human_ui", origin="human_ui",
                       kind="note", body="Synthetic historical note", created_at=at)],
    "request": [record("fictional-request", 8, task_id=ticket, requester="human_ui", created_at=at,
                       owner_snoozed=False, responses=[dict(id="fictional-answer", origin="human_ui",
                                                           created_at=at, answers=["historical"])])],
    "delivery": [record("fictional-delivery", 11, message_id="fictional-message",
                        recipient_session_id=worker, state="queued", created_at=at)],
    "attachment": [record(attachment, task_id=ticket, name="test.txt",
                          mode="managed", availability="available", size=len(attachment_bytes), sha256=file_hash)],
}
if case == "exportable-tags":
    specified["tag"] = [record("fictional-tag", 4, name="Fictional tag", sort_order=-9_007_199_254_740_993)]
    specified["storage_hold"] = [record("fictional-hold", kind="media_reference", owner_id="fictional-hold-owner",
                                        owner_kind="media_target",
                                        state="active", attachment_id=attachment,
                                        sha256=file_hash, size=len(attachment_bytes))]
if case == "exportable-received":
    specified["message"][0]["body"]["data"]["delivery_omissions"] = [
        dict(recipient_session_id=worker, binding_authorization_generation=3,
             state="not_delivered_binding_stale", project_id=project, message_id="fictional-message"),
    ]
    specified["delivery"][0]["body"]["data"]["recipient_authorization_generation"] = "3"


if exact_numbers:
    manifest = "fictional-manifest"
    request = "fictional-review-request"
    specified["manifest"] = [record(manifest, task_id=ticket, digest=digest(b"fictional manifest"),
                                    acceptance_revision=1, created_at=at)]
    specified["review_request"] = [record(request, task_id=ticket, manifest_id=manifest, gate="review",
                                          state="closed", created_at=at)]
    specified["review"] = [record("fictional-review", task_id=ticket, manifest_id=manifest,
                                  review_request_id=request, gate="review", actor=owner, verdict="pass",
                                  created_at=at, checks=[dict(result="pass", bytes="fixture-review-bytes")] +
                                  [dict(reason="x" * 3000)] * 100,
                                  evidence_measures=["fixture-exact-measure", "fixture-exact-exponent"])]
    specified["storage_hold"] = [record("fictional-expiring-hold", kind="reader", state="active",
                                        attachment_id=attachment, expires_at="fixture-exact-expiry")]


if case == "exportable-move-bounds":
    table = registry.with_name("limits.txt")
    limits = {key: int(value) for key, value in (line.split() for line in table.read_text().splitlines())}
    specified["session"].append(record("s" * (limits["entity_id_bytes"] - 1), provider="codex",
                                       project_ids=[project]))
    fields = "task_id manifest_id review_request_id gate actor verdict created_at".split()
    template = {key: specified["review"][0]["body"]["data"][key] for key in fields}
    specified["review"].append(record("fictional-control-locator", **template,
        checks=[dict(url="\u001cfile:///fictional/note.txt", bytes=1.25, result="pass")]))

    sealed = record("fictional-sealed-limit", **template, checks=[""])
    sealed["source_epic_payload"] = "payload_too_large"
    sealed["body"]["data"]["checks"][0] = "x" * (limits["sealed_line_bytes"] - len(seal(sealed)) - 2)
    specified["review"].append(sealed)

    rendered = record("fictional-rendered-limit", **template,
                       checks=[["fixture-fixed-point"] * 110_000, ""])
    details = rendered["body"]["data"]
    sql = {key: value for key, value in details.items() if key != "checks"}
    sql.update(created_at=at.replace("Z", "+00:00"), supersedes_verdict_id=None, details=details)
    base = len(json.dumps(sql, ensure_ascii=False).encode()) + 110_000 * (302 - len('"fixture-fixed-point"'))
    proof_column = len(', "_epic_bytes": ') + 8
    details["checks"][1] = "x" * (limits["verifier_row_bytes"] - base - proof_column - 2)
    specified["review"].append(rendered)


def storage_history():
    inline, paged, archive = "fictional-inline", "fictional-paged", "fictional-archive"
    kind = "ticket_object_delete"
    generation = "fictional-generation"
    plan = digest(b"synthetic archive plan")
    descriptor = dict(size=17, sha256=file_hash, relative_path="objects/old.txt", state="removed")
    jobs = [
        record(inline, 20, kind=kind, task_id=ticket, state="completed", selected_bytes="9007199254740993",
               retained_bytes=23, item_count=1, last_error_code="FICTIONAL_ERROR", cleared_bytes=17,
               processed_count=1, summary={"removed_bytes": 17}, objects=[descriptor]),
        record(paged, 21, kind=kind, task_id=ticket, state="pending", descriptor_page_generation=generation,
               descriptor_page_prefix="fictional-page:", descriptor_count=2, objects=[]),
        record("fictional-cursor", 22, kind="archive_cleanup_cursor", task_id=ticket, state="active"),
        record("fictional-finalized", 27, kind="attachment_import", task_id=ticket, state="finalized",
               objects=[dict(representation="original", final="objects/test.txt", size=len(attachment_bytes),
                             sha256=file_hash)]),
    ]
    for offset in range(2):
        jobs.append(record(f"fictional-page:{offset:016x}", 23 + offset, kind=kind, cause="descriptor_page",
            state="descriptor_page", page_parent=paged, page_generation=generation, page_offset=offset,
            objects=[descriptor | {"size": 17 + offset, "state": "retained"}]))
    specified["storage_job"] = sorted(jobs, key=lambda line: line["key"])
    specified["cleanup_job"] = [record(archive, 25, schema_version=1, record_type="cleanup_job",
        task_id=ticket, task_revision=1, settings_revision=1, state="completed", preview_id="fictional-preview",
        plan_sha256=plan, enqueued_at_ms=1796155200000, not_before_ms=1796155230120,
        items=[dict(attachment_id=attachment, attachment_revision=1, logical_bytes=17, sha256=file_hash,
                    state="removed", holds=[], same_failure_count=0)])]
    specified["cleanup_preview"] = [record("fictional-preview-row", 26, task_id=ticket,
        task_revision=1, settings_revision=1, cleanup_preview_id="fictional-preview", plan_fingerprint=plan,
        cleanup_job_plan_sha256=plan, created_at=at)]
    loss = dict(format=1, authority=f"attachment:{attachment}:preview", family="attachment_preview",
                record_id=attachment, project_id=project, task_id=ticket, relative_path="objects/missing-preview",
                kind="file", executable=False, last_known_size=17, last_known_sha256=file_hash, found_at=at)
    loss_key = "storage-managed-loss:" + digest("\0".join([
        loss["authority"], loss["relative_path"], loss["kind"], "", "", "0", "",
    ]).encode())
    catalog = seal({"objects": []})
    catalog_hash = digest(catalog)
    catalog_path = f"managed/{catalog_hash}"
    (bundle / catalog_path).write_bytes(catalog)
    files.append(dict(path=catalog_path, bytes=str(len(catalog)), sha256=catalog_hash, record_count=0))
    return [
        ("backup-historical-catalog:", [metadata("backup-historical-catalog:fictional",
            dict(path="objects/backup-catalogs/fictional", sha256=catalog_hash, size=len(catalog), object_count=0))]),
        ("storage-managed-loss:", [metadata(loss_key, loss)]),
        ("ticket-cleanup-first:", [metadata(f"ticket-cleanup-first:{project}", "fictional-retired-receipt")]),
        ("ticket-cleanup-backup-seen:", [metadata(f"ticket-cleanup-backup-seen:{job}", value) for job, value in [
            (archive, "124"), (inline, "123"), ("fictional-page:0000000000000001", "125"),
        ]]),
        ("ticket-cleanup-copy-retry-seen:", [metadata(f"ticket-cleanup-copy-retry-seen:{job}", True)
                                            for job in (inline, "fictional-page:0000000000000001")]),
    ]


if case.startswith("exportable"):
    import sqlite3

    capture = root / "capture"
    managed = capture / "managed/objects"
    managed.mkdir(parents=True)
    (managed / "test.txt").write_bytes(attachment_bytes)
    db_file = capture / "database.sqlite"
    db = sqlite3.connect(db_file)
    external = []
    db.create_collation("checklist_storage_v2", lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
    schema = Path(__file__).parent.parent / "7Aa/schema.sql"
    db.executescript(schema.read_text())
    fixture_store = "00000000-0000-4000-8000-00000000006a"
    fixture_capture = "00000000-0000-4000-8000-00000000006b"
    identity = dict(format_version=1, logical_store_id=fixture_store, incarnation=source,
                    database_generation=1, schema_revision=6, state="ready")
    db.executemany("INSERT INTO metadata VALUES (?,?)", [
        ("store_identity", seal(identity).decode()),
        ("incarnation", source),
    ])
    if case == "exportable-move-bounds":
        db.executemany("INSERT INTO metadata VALUES (?,?)", [
            ("ticket-cleanup-planning:" + project, '{"limits":[{"maximum":1.25}]}'),
            ("ticket-cleanup-pass-results:" + project, '[{"bytes":1.25,"result":"pass"}]'),
        ])
    if case == "exportable-backup-event":
        db.execute("INSERT INTO events VALUES (?,?,?,?,?,?,?,?)",
            (1, "fictional-scoped-backup", project, None, "legacy-agent", "backup_created", at,
             seal(dict(origin="agent", session_id=worker, reason="Synthetic backup",
                 command_id="00000000-0000-4000-8000-0000000000c1",
                 operation_id="00000000-0000-4000-8000-0000000000c2",
                 manifest_sha256=digest(b"scoped backup manifest"),
                 captured_at=at, verified_at=at, project_ids=[project])).decode()))
    if case == "exportable-project-activity":
        db.executemany("INSERT INTO events VALUES (?,?,?,?,?,?,?,?)", [
            (1, "fictional-bulk-edit", project, None, owner, "task_bulk_edit", at,
             seal(dict(affected_count=1)).decode()),
            (2, "fictional-bulk-undo", project, None, owner, "task_bulk_undo", at,
             seal(dict(affected_count=1)).decode()),
            (3, "fictional-release-set", project, None, owner, "release_set_completed", at,
             seal(dict(release_set="Synthetic release", task_ids=[ticket])).decode()),
            (4, "fictional-unknown-activity", project, None, owner, "future_event_variant", at,
             seal(dict(task_ids=[ticket])).decode()),
            (5, "fictional-global-restore", None, None, owner, "restore_copy_created", at,
             seal(dict(origin="human_ui")).decode()),
        ])
    if case == "exportable-backup-pins":
        manifest = digest(b"settings-only backup pin")
        operation = "00000000-0000-4000-8000-0000000000c3"
        path = "/fictional/swift/backups/snapshot-" + operation
        db.executemany("INSERT INTO metadata VALUES (?,?)", [
            ("backup-retention-settings", seal(dict(newest_count=8, daily_days=13, daily_timezone="UTC",
                owner_confirmed=True, automatic_prune=True,
                pins=[dict(path=path, manifest_sha256=manifest)])).decode()),
            ("backup-generation:" + operation, seal(dict(operation_id=operation, state="complete",
                manifest_sha256=manifest, summary=dict(path=path, captured_at=at, verified_at=at))).decode()),
        ])
    if case == "exportable-backup-protection":
        def protection(suffix, purpose):
            operation = "00000000-0000-4000-8000-0000000000" + suffix
            return dict(operation_id=operation, path="/fictional/swift/backups/snapshot-" + operation,
                protected=True, manifest_sha256=digest(purpose),
                source_fingerprint=digest(b"synthetic source"),
                target_migration_checksum=digest(b"synthetic schema"))

        db.executemany("INSERT INTO metadata VALUES (?,?)", [
            ("preupgrade_snapshot", seal(protection("c4", b"current upgrade backup")).decode()),
            ("backup-protected-history", seal([protection("c5", b"previous upgrade backup")]).decode()),
        ])
    if case == "exportable-history":
        triage = "fictional-triage"
        prior = dict(id="prior-orchestration", session_id=worker, state="active", started_at=at,
                     revision=1, session_authorization_generation="fixture-generation")
        ended = dict(prior, state="taken_over", finished_at="2026-12-01T20:01:00Z", revision=2)
        current = dict(id="next-orchestration", session_id=worker, state="finished", started_at=at,
                       finished_at="2026-12-01T20:02:00Z", previous_orchestration_id=prior["id"],
                       revision=2, session_authorization_generation="fixture-generation")
        specified["group"].append(record(triage, 4, key="FIC-T1", name="Historical triage",
                                         kind="triage", task_ids=[], orchestration=current))
        db.executemany("INSERT INTO events VALUES (?,?,?,?,?,?,?,?)", [
            (1, "fictional-started", project, triage, owner, "triage_orchestration_start", at,
             seal({"orchestration": prior}).decode()),
            (2, "fictional-taken-over", project, triage, owner, "triage_orchestration_taken_over", at,
             seal({"orchestration": ended}).decode()),
            (3, "fictional-finished", project, triage, owner, "triage_orchestration_finish", at,
             seal({"orchestration": current}).decode()),
        ])
        db.executemany("INSERT INTO metadata VALUES (?,?)", [
            ("checklist-orchestrator-designation", seal(dict(revision=12,
                grantID="00000000-0000-4000-8000-0000000000af", incarnation=source,
                registration=None, ownerAnswer=None, confirmationSequence=1, lastRevocationSequence=3)).decode()),
            ("backup-retention-settings", seal(dict(newest_count=8, daily_days=13, daily_timezone="UTC",
                owner_confirmed=True, automatic_prune=True)).decode()),
            ("restore_receipt", seal(dict(format=1, state="complete",
                command_id="00000000-0000-4000-8000-0000000000b0", principal=owner,
                intent_digest=digest(b"synthetic restore command"), manifest_sha256=digest(b"prior backup"),
                source_store_id=fixture_store, incarnation=source, restored_at=at, dispatch="quarantined")).decode()),
        ])
    if case in ("exportable-graph", "exportable-graph-single", "exportable-kept-pages"):
        receipt, round_id = "fictional-delete-receipt", "fictional-deleted-round"
        command_id = "00000000-0000-4000-8000-0000000000da"
        generation = "00000000-0000-4000-8000-0000000000db"
        prefix = f"ticket-byte-page:{digest(receipt.encode())}:{generation}:"
        count = 129 if case == "exportable-graph" else 1
        kept = [dict(attachment_id=attachment, task_id=ticket)]
        if case == "exportable-kept-pages":
            specified["status"][0]["body"]["data"].update(name="Done", category="done")
            kept = []
            for n in reversed(range(65)):
                ident = f"fictional-kept-{n:02}"
                name = f"reference-{n:02}.txt"
                specified["attachment"].append(record(ident, task_id=ticket, artifact_id=ident,
                    name=name, mode="external_reference", path=f"/fictional/workspace/{name}",
                    availability="available", size=len(attachment_bytes), sha256=file_hash))
                external.append(f"attachment:{ident}")
                kept.append(dict(attachment_id=ident, task_id=ticket, task_key="FIC-1",
                                 status="kept", reason="kept_with_ticket"))
        audit = dict(project_id=project, round_id=round_id, deleted=True, reason="Synthetic deletion",
            kept_attachment_count=len(kept), kept_attachments=[])
        command_digest = digest(command_id.encode())
        header = record(receipt, kind="ticket_object_delete", cause="media_round_delete", state="completed",
            round_id=round_id, task_id=round_id, parent_principal=owner, parent_command_id=command_id,
            intent_digest=command_digest, descriptor_page_generation=generation, descriptor_page_prefix=prefix,
            descriptor_count=count, media_graph_cleanup_state="pending", objects=[], deletion=audit)
        pages = []
        for offset in range(0, count, 128):
            descriptor = [dict(relative_path=f"objects/old-{n}.bin", representation="original")
                          for n in range(offset, min(offset + 128, count))]
            pages.append(record(f"{prefix}{offset:016x}", kind="ticket_object_delete", cause="descriptor_page",
                state="descriptor_page", page_parent=receipt, page_generation=generation, page_offset=offset,
                page_state="completed", objects=[dict(file, state="removed") for file in descriptor],
                media_initial_files=[dict(file, status="held", reason="reader_lease",
                                          reasons=["reader_lease", "backup_required"]) for file in descriptor]))
        specified["storage_job"] = [header, *pages]
        db.executemany("INSERT INTO metadata VALUES (?,?)", [
            (f"media-round-deletion-kept:{receipt}:{offset:08}", seal(kept[offset:offset + 64]).decode())
            for offset in range(0, len(kept), 64)
        ])
        db.execute("INSERT INTO commands VALUES (?,?,?,?)",
            (owner, command_id, command_digest, seal(dict(_media_deletion_receipt=receipt,
                                                        project_id=project, round_id=round_id)).decode()))
    if case == "exportable-tags":
        replay = "00000000-0000-4000-8000-000000000079"
        db.execute("INSERT INTO commands(rowid,principal,command_id,digest,result) VALUES (?,?,?,?,?)",
                   (4, owner, replay, digest(replay.encode()),
                    seal(dict(project_id=project, method="ticket_get", data={"id": ticket})).decode()))
    if exact_numbers:
        command_id = "00000000-0000-4000-8000-00000000009e"
        db.execute("INSERT INTO commands VALUES (?,?,?,?)", (owner, command_id, digest(command_id.encode()),
            seal(dict(project_id=project, method="ticket_get", data={"reason": "x" * 130_000,
                      "evidence_measures": ["fixture-exact-exponent", "fixture-exact-measure"],
                      "checks": [{"result": "pass", "bytes": "fixture-review-bytes"}]})).decode()))
        inline_id = "00000000-0000-4000-8000-00000000009d"
        db.execute("INSERT INTO commands VALUES (?,?,?,?)", (owner, inline_id, digest(inline_id.encode()),
            seal(dict(project_id=project, method="ticket_get",
                      data={"evidence_measures": ["fixture-exact-measure"],
                            "checks": [{"result": "pass", "bytes": "fixture-review-bytes"}]})).decode()))
        db.execute("INSERT INTO metadata VALUES (?,?)",
                   ("command_retention_marks", seal([["fixture-exact-expiry", 2]]).decode()))
    # Reserve all explicit SQLite record rowids before allocating fixture-only
    # rows without storage order, including rows preceding the explicit IDs.
    rows = [(name, line) for name, lines in specified.items() for line in lines]
    for name, line in sorted(rows, key=lambda entry: entry[1]["source_ordinal"] is None):
        data = line["body"]["data"]
        if name == "attachment" and data["mode"] == "managed":
            data["path"] = "objects/test.txt"
        db.execute("INSERT INTO records(rowid,id,project_id,type,revision,data) VALUES (?,?,?,?,?,?)",
                   (line["source_ordinal"], line["key"][0], project, name, line["revision"], seal(data).decode()))
    db.execute("INSERT INTO events VALUES (?,?,?,?,?,?,?,?)",
               (9, "fictional-unknown-event", project, ticket, owner, "future_event_variant", at,
                seal(dict(key="FIC-1")).decode()))
    created = {"key": "FIC-1"}
    if exact_numbers:
        created["evidence_measures"] = ["fixture-exact-measure"]
    db.execute("INSERT INTO events VALUES (?,?,?,?,?,?,?,?)",
               (10, "fictional-export-event", project, ticket, owner, "task_created", at,
                seal(created).decode()))
    db.execute("UPDATE sqlite_sequence SET seq=? WHERE name='events'", (int(event_high_water),))
    db.commit()
    counts = {table: db.execute(f"SELECT count(*) FROM {table}").fetchone()[0]
              for table in ("metadata", "records", "commands", "events", "cursors")}
    record_families = dict(db.execute("SELECT type,count(*) FROM records GROUP BY type"))
    db.close()
    asset = dict(descriptor=dict(relativePath="objects/test.txt", executable=False, kind="file",
                                 expectedSHA256=file_hash, expectedSize=len(attachment_bytes),
                                 authorities=[f"attachment:{attachment}:original"]),
                 sha256=file_hash, size=len(attachment_bytes))
    snapshot = dict(format=1, kind="checklist-store-snapshot", operationID=fixture_capture,
                    storeID=fixture_store, sourceRoot=sys.argv[3] if len(sys.argv) > 3
                    else "/fictional/swift/exportable-source", schema=6,
                    databaseSize=db_file.stat().st_size, databaseSHA256=digest(db_file.read_bytes()),
                    objects=[asset], unavailable=[], externalReferences=sorted(external), tableRows=counts,
                    recordFamilies=record_families, capturedAt=at, managedLossProtocol=1)
    encoded = seal(snapshot)
    (capture / "manifest.json").write_bytes(encoded)
    (capture / "intent.json").write_bytes(seal(dict(format="1", kind=snapshot["kind"],
        operation_id=fixture_capture, store_id=fixture_store, source_root=snapshot["sourceRoot"])))
    marker = dict(format="checklist-source-fence", version=1, fence_id=fence_id, source_incarnation=source,
                  source_manifest_sha256=digest(encoded), captured_at=at)
    (root / "fence.json").write_bytes(seal(marker))
    sys.exit(0)

retained = "00000000-0000-4000-8000-00000000007c"
overlap = "00000000-0000-4000-8000-00000000007e"
worker_command = "00000000-0000-4000-8000-00000000007a"
interrupted = "00000000-0000-4000-8000-00000000007d"
operation = operation_id(owner, interrupted)
intent = digest(interrupted.encode())
op = dict(operation_id=operation, principal=owner, command_id=interrupted,
          method="backup_create", digest=intent, project_id=project,
          state="failed", finished_at=at, incarnation=source,
          error={"code": "OPERATION_INTERRUPTED", "details": {"reason": "service_restarted"}})
anchor = dict(operation_id=operation, principal=owner, command_id=interrupted,
              method="backup_create", intent_digest=intent, project_id=project,
              source_incarnation=source, semantic_commit=False)
if case == "bad-anchor":
    anchor["intent_digest"] = "0" * 64

files = [dict(path=file_path, bytes=str(len(attachment_bytes)), sha256=file_hash, record_count=0)]
families = []


def family(table, label, rows, excluded=0):
    content = b"".join(seal(line) + b"\n" for line in rows)
    path = None
    sha = digest(content)
    counts = {}
    if excluded:
        counts["excluded"] = excluded
    if rows:
        path = f"records/{table}--{label.rstrip(':')}.ndjson"
        (bundle / path).write_bytes(content)
        files.append(dict(path=path, bytes=str(len(content)), sha256=sha, record_count=len(rows)))
        for item in rows:
            state = item["disposition"]
            counts[state] = counts.get(state, 0) + 1
    families.append(dict(table=table, label=label, counts=counts, sha256=sha, path=path))


commands = [
    command(owner, retained, {"project_id": project, "method": "ticket_get", "data": {"id": ticket}}),
    command(owner, overlap, {"project_id": project, "method": "ticket_get", "data": {"id": ticket}}),
    command("legacy-owner-alias", overlap, {"project_id": project, "method": "ticket_get", "data": {"id": "other"}}),
    command(worker, worker_command, {"project_id": project, "method": "ticket_get", "data": {"id": ticket}}),
]
events = [event(10, "historical-event", "task_created", {"task_id": ticket}, ticket)]
metas = [("command-operation:", [metadata(f"command-operation:{operation}", op, command_anchor=anchor)])]
if case == "storage-history":
    metas.extend(storage_history())
if case == "object-references":
    from object_references import add_object_records

    additional_objects = add_object_records(bundle, files, specified, record, at)
if case == "many-objects":
    from many_objects import add_many_objects

    many_inventory = add_many_objects(bundle, files, specified, record, ticket, project)
retired = []
if case in ("committed-backup", "foreign-backup"):
    backup = "00000000-0000-4000-8000-00000000001b"
    manifest = digest(b"synthetic backup manifest")
    reply = {"command_id": interrupted, "data": {"format": "checklist-store-snapshot",
        "status": "complete", "operation_id": backup, "manifest_sha256": manifest}}
    if case == "committed-backup":
        reply["data"]["bytes"] = "fixture-exact-exponent"
        reply["data"]["reason"] = "x" * int(next(line.split()[1] for line in registry.with_name("limits.txt").read_text().splitlines()
                                                if line.startswith("inline_payload_bytes ")))
    commands.append(command(owner, interrupted, reply))
    original_error_slot = operation_id(owner, f"error:{operation}")
    op["error_result_command_id"] = original_error_slot
    retired.append(row([owner, original_error_slot], {"legacy_digest": digest(f"operation-error:{intent}".encode()),
                   "result": {"pruned": True}}, "tombstoned"))
    proof = dict(source_incarnation=source, principal=owner, command_id=interrupted,
                 intent_digest=intent, method="backup_create", project_id=project, semantic_commit=True,
                 command_disposition="retained", backup_id=backup, manifest_sha256=manifest,
                 event_id="fictional-backup-event", receipt=reply)
    metas = [("command-operation:", [metadata(f"command-operation:{operation}", op, backup_commit_proof=proof)]),
             ("backup-generation:", [metadata(f"backup-generation:{backup}",
                 dict(operation_id=backup, manifest_sha256=manifest, state="complete"))])]
    events.insert(0, event(9, "fictional-backup-event", "backup_created",
                           {"command_id": interrupted, "operation_id": backup, "manifest_sha256": manifest}))
    if case == "foreign-backup":
        proof["source_incarnation"] = "00000000-0000-4000-8000-00000000002b"
if case in ("settled-deletion", "settled-deletion-inline"):
    receipt = "fictional-deletion"
    round_id = "fictional-deleted-round"
    page_generation = "fictional-page-generation"
    page_prefix = "fictional-page:"
    page_id = f"{page_prefix}{0:016}"
    delete_command = "00000000-0000-4000-8000-0000000000da"
    descriptor = dict(relative_path="objects/fictional-old", representation="original", state="removed",
                      size=17, sha256=file_hash)
    initial = dict(descriptor, status="held", reason="pending_cleanup", reasons=["pending_cleanup"])
    reply = {"_media_deletion_receipt": receipt, "project_id": project, "round_id": round_id}
    if case == "settled-deletion-inline":
        reply["files"] = [initial]
    commands.append(command(owner, delete_command, reply))
    rows = [
        record(receipt, 12, kind="ticket_object_delete", cause="media_round_delete", state="completed",
               round_id=round_id, task_id=round_id, parent_principal=owner, parent_command_id=delete_command,
               intent_digest=digest(delete_command.encode()), descriptor_page_generation=page_generation,
               descriptor_page_prefix=page_prefix, descriptor_count=1, media_graph_cleanup_state="pending",
               objects=[], selected_bytes=17, retained_bytes=0, cleared_bytes=17, processed_count=1,
               summary={"removed_bytes": 17},
               deletion={"project_id": project, "round_id": round_id, "deleted": True, "kept_attachment_count": 1}),
        record(page_id, kind="ticket_object_delete", cause="descriptor_page", state="descriptor_page",
               page_parent=receipt, page_generation=page_generation, page_offset=0,
               objects=[descriptor], media_initial_files=[initial]),
    ]
    specified["storage_job"] = sorted(rows, key=lambda line: line["key"])
    metas.extend([
        ("media-round-deletion-kept:", [metadata(f"media-round-deletion-kept:{receipt}:00000000",
                                                [{"attachment_id": attachment}])]),
        ("ticket-cleanup-backup-seen:", [metadata(f"ticket-cleanup-backup-seen:{receipt}", "82")]),
        ("ticket-cleanup-copy-retry-seen:", [metadata(f"ticket-cleanup-copy-retry-seen:{page_id}", True)]),
    ])
    if case == "settled-deletion-inline":
        header = rows[0]["body"]["data"]
        for key in ("descriptor_page_generation", "descriptor_page_prefix", "descriptor_count"):
            del header[key]
        header["objects"] = [descriptor]
        specified["storage_job"] = rows[:1]
        metas.pop()

if case.startswith("unknown-event-"):
    marker = {"result_redacted": True, "reason": "unrecognized_event_variant"}
    disposition = "redacted"
    if case == "unknown-event-unredacted":
        disposition = "retained"
    if case == "unknown-event-extra-field":
        marker["extra"] = True
    if case == "unknown-event-wrong-flag":
        marker["result_redacted"] = 1
    events.append(event(11, "unknown-event", "future_legacy_kind", marker) | {"disposition": disposition})
if case == "replay-cutover":
    metas.append(("command_retention_marks", [metadata("command_retention_marks", [[1796155200, 1]])]))
    op["state"] = "queued"
    del op["finished_at"], op["error"]
    retired.append(command(owner, "00000000-0000-4000-8000-000000000078", {"pruned": True}, "tombstoned"))

redacted = [command(owner, retained, {"data": {}}, "redacted")] if case == "conflicting-receipt" else []
for ordinal, receipt in enumerate(commands + retired + redacted, 1):
    receipt["source_ordinal"] = str(ordinal)
family("commands", "retained", sorted(commands, key=lambda line: line["key"]))
if retired:
    family("commands", "tombstoned", retired)
if redacted:
    family("commands", "redacted", redacted)
family("cursors", "excluded", [], 1)
family("events", "events", events)
for label, rows in metas:
    family("metadata", label, rows)
ordered_records = {"project", "status", "tag", "group", "task", "message", "request", "delivery"}
for name in sorted(registry.read_text().split()):
    records = specified.get(name, [])
    for line in records:
        ordered = name in ordered_records or (
            name == "storage_job" and line["body"]["data"].get("cause") == "media_round_delete"
        )
        if ordered and line["source_ordinal"] is None:
            raise ValueError(f"fixture lacks a SQLite row ID for {name}")
        if not ordered:
            line["source_ordinal"] = None
    family("records", name, records)
family("sqlite_sequence", "events", [row(["events"], {"seq": event_high_water})])

inventory = [dict(state="captured", source_locator="objects/test.txt", executable=False,
                  kind="file", bytes=str(len(attachment_bytes)), sha256=file_hash, locator=file_path,
                  source=dict(family="attachment", source_ref=attachment, representation="original",
                              project_id=project, ticket_id=ticket))]
if case == "storage-history":
    catalog = next(rows[0]["body"]["value"] for label, rows in metas if label == "backup-historical-catalog:")
    inventory.extend([
        inventory[0] | {"source": dict(family="storage_job", source_ref="fictional-finalized",
            representation="final:original", project_id=project, ticket_id=ticket)},
        dict(state="captured", source_locator=catalog["path"], executable=False, kind="file",
             bytes=str(catalog["size"]), sha256=catalog["sha256"], locator=f"managed/{catalog['sha256']}",
             source=dict(family="metadata", source_ref="backup-historical-catalog:fictional",
                         representation="historical_catalog", project_id=None, ticket_id=None)),
    ])
if case == "object-references":
    inventory.extend(additional_objects)
if case == "many-objects":
    inventory.extend(many_inventory)
capture = root / "capture"
capture.mkdir()
capture_manifest = dict(storeID="00000000-0000-4000-8000-00000000006a",
                        operationID="00000000-0000-4000-8000-00000000006b",
                        databaseSHA256=digest(b"fictional SQLite"), databaseSize=42)
encoded = seal(capture_manifest)
(capture / "manifest.json").write_bytes(encoded)
fingerprint = digest(seal(dict(store_id=capture_manifest["storeID"],
    capture_operation_id=capture_manifest["operationID"], capture_manifest_sha256=digest(encoded),
    sqlite_sha256=capture_manifest["databaseSHA256"], sqlite_bytes=str(capture_manifest["databaseSize"]))))
lines = dict(families=families, files=sorted(files, key=lambda f: f["path"]), managed_inventory=inventory,
             source_fence_id=fence_id, source_fingerprint=fingerprint, source_incarnation=source)
manifest = dict(lines, format="checklist-move", version=1, schema_version=6, captured_at=at,
                exporter_build="7Ab-fictional-fixture", event_head=str(events[-1]["key"][0]),
                sqlite_event_high_water=event_high_water,
                source_snapshot_id=digest(seal(lines)))
(bundle / "manifest.json").write_bytes(seal(manifest) + b"\n")
marker = dict(format="checklist-source-fence", version=1, fence_id=fence_id,
              source_incarnation=source, source_manifest_sha256=digest(encoded), captured_at=at)
(root / "fence.json").write_bytes(seal(marker))
