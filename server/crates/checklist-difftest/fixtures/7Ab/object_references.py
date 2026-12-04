"""The media graph shares an attachment original with the ordinary storage graph."""

import hashlib
import json


def add_object_records(bundle, files, specified, record, at):
    project = specified["project"][0]["body"]["data"]
    attachment = specified["attachment"][0]["body"]["data"]
    task, item, candidate, target = attachment["task_id"], "ref-item", "ref-candidate", "ref-target"
    digest, size = attachment["sha256"], attachment["size"]
    slot = dict(slot_id="frame", attachment_id=attachment["id"], sha256=digest, size=size, media_kind="image")
    artifact = dict(artifact_id=attachment["id"], sha256=digest)
    evidence_ref = dict(kind="attachment", attachment_id=attachment["id"], sha256=digest)
    evidence = dict(artifact_refs=[artifact], acceptance_evidence=[dict(evidence_refs=[evidence_ref])])
    request = specified["request"][0]["body"]["data"]
    request.update(target_attachment_id=attachment["id"], target_sha256=digest)
    request["responses"][0].update(files=[dict(mode="managed", artifact_refs=[artifact])],
                                   inspected_images=[artifact | {"target_manifest_id": "ref-work-manifest"}])
    basis = hashlib.sha256(b"fixture media basis").hexdigest()
    specified.update({
        "media_round": [record("ref-round", task_id=task)],
        "media_item": [record(item, task_id=task, round_id="ref-round")],
        "media_candidate": [record(candidate, item_id=item, slots=[slot])],
        "media_intake_row": [record("ref-row", item_id=item, candidate_id=candidate, slot_id="frame",
                                   sha256=digest, size=size, media_kind="image", capture_state="committed",
                                   record_references=[dict(type="media_intake", id="ref-intake")])],
        "media_item_target": [record(target, item_id=item, candidate_ids=[candidate], review_basis_signature=basis)],
        "media_intake": [record("ref-intake", row_ids=["ref-row"])],
        "media_owner_decision": [record("ref-decision", item_id=item, target_id=target, candidate_ids=[candidate],
                                       review_basis_signature=basis)],
        "media_round_manifest": [record("ref-manifest", items=[dict(item_id=item, target_id=target, target_revision=1,
                                                                   review_basis_signature=basis)])],
        "manifest": [record("ref-work-manifest", task_id=task, acceptance_revision=1, created_at=at,
                            digest=hashlib.sha256(json.dumps(evidence, sort_keys=True, separators=(",", ":")).encode())
                            .hexdigest(), evidence=evidence)],
        "storage_hold": [record("ref-hold", kind="media_reference", owner_id="ref-owner", state="active",
                                attachment_id=attachment["id"], sha256=digest, size=size)],
        "cleanup_job": [record("ref-cleanup", 22, task_id=task, state="canceled", items=[
            dict(attachment_id=attachment["id"], attachment_revision=1, logical_bytes=size, sha256=digest,
                 state="canceled"),
            dict(attachment_id=attachment["id"], attachment_revision=2, logical_bytes=size, sha256=digest,
                 state="canceled"),
        ])],
    })
    inventory = []
    for family, owner, scope, rep, source_path, data in [
        ("attachment", attachment, task, "preview", "objects/test-preview.png", b"synthetic preview\n"),
        ("project", project, None, "icon", "icons/test-icon.png", b"synthetic icon\n"),
    ]:
        sha = hashlib.sha256(data).hexdigest()
        locator = f"managed/{sha}"
        (bundle / locator).write_bytes(data)
        files.append(dict(path=locator, bytes=str(len(data)), sha256=sha, record_count=0))
        inventory.append(dict(state="captured", kind="file", executable=False, source_locator=source_path,
                              bytes=str(len(data)), sha256=sha, locator=locator,
                              source=dict(family=family, source_ref=owner["id"], representation=rep,
                                          project_id=project["id"], ticket_id=scope)))
        if rep == "preview":
            attachment["preview_path"] = source_path
            specified["storage_job"] = [record("ref-preview-job", 23, kind="ticket_object_delete",
                task_id=task, state="completed", objects=[
                    dict(owner_ids=[attachment["id"]], representation=rep, relative_path=source_path,
                         sha256=sha, size=len(data), state="retained"),
                ])]
            specified["cleanup_preview"] = [record("ref-cleanup-preview", 24, task_id=task, task_revision=1,
                settings_revision=1, cleanup_preview_id="ref-preview", plan_fingerprint=digest, created_at=at,
                attachment_ids=[attachment["id"]])]
        else:
            project["icon_path"] = source_path
            project["icon_asset"] = dict(id="ref-icon", sha256=sha)
    return inventory
