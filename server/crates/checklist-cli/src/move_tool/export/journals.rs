use super::{
    Result,
    capture::{is_digest, metadata},
    paths::parts,
    projection::{command_body, command_shape, is_pruned, parse},
    public_error, refusal, scoped, sha256,
    sqlite::Database,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

pub(super) const KEPT: &str = "media-round-deletion-kept:";

#[derive(Clone, Copy)]
pub(super) enum Metadata {
    Json,
    Text,
    Ordinal,
    Presence,
    Excluded,
}

pub(super) fn metadata_family(key: &str) -> Result<(&str, Metadata)> {
    use Metadata::{Excluded, Json, Ordinal, Presence, Text};
    let name = key
        .split_once(':')
        .map(|(namespace, _)| &key[..namespace.len() + 1])
        .unwrap_or(key);
    if key == name && name.ends_with(':') {
        return Err(scoped("metadata", key, "empty namespace identifier"));
    }
    let disposition = match name {
        "incarnation" | "command-operation-purge-epoch" | "command-operation-purge-epoch:" => Text,
        "ticket-cleanup-backup-seen:" | "triage-note-cutover:" => Ordinal,
        "ticket-cleanup-copy-retry-seen:" => Presence,
        "cursor_seal_key"
        | "ticket-cleanup-byte-project"
        | "ticket-cleanup-byte-cursor:"
        | "ticket-cleanup-cursor:"
        | "ticket-cleanup-next:"
        | "ticket-cleanup-sweep-next:"
        | "work-health-relay:"
        | "backup-receipts-v5-vacuum"
        | "done-evidence-backup-attempt"
        | "backup-automatic-prune-due"
        | "managed-capture-paths-v3" => Excluded,
        "store_identity"
        | "schema_migrations"
        | "preupgrade_snapshot"
        | "restore_receipt"
        | "checklist-orchestrator-designation"
        | "command-operation:"
        | "command_retention_marks"
        | "storage-command:"
        | "storage-managed-loss:"
        | "storage-copy-usage:"
        | "storage-last-verified-backup"
        | "storage-last-verified-rehearsal"
        | "storage-backup-capacity-attention"
        | "storage-backup-missing-attachment-attention"
        | "backup-generation:"
        | "backup-historical-catalog:"
        | "backup-protected-history"
        | "backup-retention-settings"
        | "backup-automatic-prune-pending"
        | "backup-automatic-prune-last"
        | "backup-automatic-prune-fenced:"
        | "backup-prune-intent:"
        | "backup-pruned:"
        | "done-evidence-backup-status"
        | "ticket-cleanup-planning:"
        | "ticket-cleanup-pass-results:"
        | "ticket-cleanup-preparation:"
        | "ticket-cleanup-retries:"
        | "ticket-cleanup-removal-fence:"
        | KEPT => Json,
        "ticket-cleanup-first:" => Text,
        "media-round-deletion-graph:"
        | "media-round-deletion-history:"
        | "media-round-deletion-member:"
        | "media-round-deletion-successor:" => {
            return Err(scoped(
                "metadata",
                key,
                "unfinished media-round deletion or history journal",
            ));
        }
        _ => return Err(scoped("metadata", key, "unrecognized namespace")),
    };
    Ok((name, disposition))
}

pub(super) fn metadata_value(raw: Option<&str>, disposition: Metadata) -> Result<Value> {
    if matches!(disposition, Metadata::Excluded | Metadata::Presence) {
        return Ok(if matches!(disposition, Metadata::Presence) {
            true.into()
        } else {
            Value::Null
        });
    }
    let raw = raw.ok_or_else(|| refusal("missing recognized metadata value"))?;
    match disposition {
        Metadata::Json => parse(raw),
        Metadata::Text => Ok(raw.into()),
        Metadata::Ordinal => Ok(raw
            .parse::<i64>()
            .map_err(|_| refusal("invalid metadata ordinal"))?
            .to_string()
            .into()),
        Metadata::Presence | Metadata::Excluded => unreachable!(),
    }
}

pub(super) fn command_receipt(
    db: &Database<'_>,
    principal: &str,
    id: &str,
) -> Result<Option<(String, Value)>> {
    let mut rows =
        db.query("SELECT digest,result FROM commands WHERE principal=?1 AND command_id=?2")?;
    rows.bind(1, principal)?;
    rows.bind(2, id)?;
    rows.next()?
        .map(|row| -> Result<_> { Ok((row.text(0)?.to_owned(), parse(row.text(1)?)?)) })
        .transpose()
}

#[derive(Default)]
pub(super) struct OperationEvidence {
    pub(super) backup_commit_proof: Option<Value>,
    pub(super) command_anchor: Option<Value>,
}

/// Preserve a source operation even when acceptance reserved the original
/// command in metadata and execution never inserted a commands row.
pub(super) fn operation_evidence(
    db: &Database<'_>,
    key: &str,
    value: &Value,
    incarnation: Uuid,
) -> Result<OperationEvidence> {
    let id = key
        .strip_prefix("command-operation:")
        .ok_or_else(|| refusal("invalid operation metadata key"))?;
    let principal = required(value, "principal")?;
    let command = required(value, "command_id")?;
    let digest = required(value, "digest")?;
    let observed_incarnation = required(value, "incarnation")?;
    let method = required(value, "method")?;
    let project = value.get("project_id").and_then(Value::as_str);
    if Uuid::parse_str(command).is_err()
        || id != operation_id(principal, command)?
        || value["operation_id"] != id
        || !is_digest(digest)
        || !matches!(
            value["state"].as_str(),
            Some("queued" | "running" | "succeeded" | "failed")
        )
    {
        return Err(refusal("command operation identity or state is invalid"));
    }
    if let Some(id) = value.get("error_result_command_id") {
        let expected_slot = operation_id(
            principal,
            &format!(
                "error:{}",
                value["operation_id"].as_str().unwrap_or_default()
            ),
        )?;
        if id != &expected_slot {
            return Err(refusal("private operation error has the wrong source slot"));
        }
        if let Some(saved) = command_digest(db, principal, &expected_slot)?
            && saved != sha256(format!("operation-error:{digest}").as_bytes())
        {
            return Err(refusal("private operation error slot intent disagrees"));
        }
    }
    let Some(original_digest) = command_digest(db, principal, command)? else {
        return Ok(OperationEvidence {
            command_anchor: Some(json!({"principal":principal,"command_id":command,
                "operation_id":id,"intent_digest":digest,"method":method,"project_id":project,
                "source_incarnation":observed_incarnation,"semantic_commit":false})),
            backup_commit_proof: None,
        });
    };
    if original_digest != digest
        || Uuid::parse_str(observed_incarnation).ok() != Some(incarnation)
        || method != "backup_create"
        || value["state"] != "failed"
    {
        return Ok(OperationEvidence::default());
    }
    let Some((_, receipt)) = command_receipt(db, principal, command)? else {
        return Ok(OperationEvidence::default());
    };
    let Some(witness) = backup_event(db, principal, command, project)? else {
        return Ok(OperationEvidence::default());
    };
    let body = receipt.get("data").unwrap_or(&receipt);
    let retired = is_pruned(&receipt);
    if !retired
        && (receipt["command_id"] != command
            || receipt.get("error").is_some()
            || body["status"] != "complete"
            || body["format"] != "checklist-store-snapshot"
            || body["operation_id"] != witness.operation
            || body["manifest_sha256"] != witness.manifest)
    {
        return Ok(OperationEvidence::default());
    }
    let Some(generation) = metadata(db, &format!("backup-generation:{}", witness.operation))?
    else {
        return Ok(OperationEvidence::default());
    };
    let generation = parse(&generation)?;
    if generation["operation_id"] != witness.operation
        || generation["manifest_sha256"] != witness.manifest
        || generation["state"] != "complete"
        || generation
            .get("incarnation")
            .is_some_and(|v| v.as_str().and_then(|s| Uuid::parse_str(s).ok()) != Some(incarnation))
    {
        return Ok(OperationEvidence::default());
    }
    let (disposition, projection) = command_shape(&receipt)?;
    let (receipt, _) = command_body(receipt, projection, disposition)?;
    Ok(OperationEvidence {
        command_anchor: None,
        backup_commit_proof: Some(json!({
            "source_incarnation":incarnation,"principal":principal,"command_id":command,
            "intent_digest":digest,"method":method,"project_id":project,"semantic_commit":true,
            "command_disposition":disposition,"backup_id":witness.operation,"manifest_sha256":witness.manifest,
            "event_id":witness.id,"receipt":receipt,
        })),
    })
}

fn operation_id(principal: &str, command: &str) -> Result<String> {
    let hash = sha256(format!("{principal}\0{command}").as_bytes());
    Ok(Uuid::parse_str(&hash[..32])?.to_string())
}

fn command_digest(db: &Database<'_>, principal: &str, command: &str) -> Result<Option<String>> {
    let mut rows = db.query("SELECT digest FROM commands WHERE principal=?1 AND command_id=?2")?;
    rows.bind(1, principal)?;
    rows.bind(2, command)?;
    rows.next()?
        .map(|row| row.text(0).map(str::to_owned))
        .transpose()
}

struct BackupEvent {
    id: String,
    operation: String,
    manifest: String,
}

fn backup_event(
    db: &Database<'_>,
    principal: &str,
    command: &str,
    project: Option<&str>,
) -> Result<Option<BackupEvent>> {
    let mut rows = db.query(
        "SELECT id,data FROM events WHERE project_id IS ?1 AND kind='backup_created' AND actor=?2
        AND CASE WHEN json_valid(data) THEN json_extract(data,'$.command_id')=?3 ELSE 0 END",
    )?;
    rows.bind_optional(1, project)?;
    rows.bind(2, principal)?;
    rows.bind(3, command)?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let body = parse(row.text(1)?)?;
    let (Some(operation), Some(manifest)) = (
        body["operation_id"].as_str(),
        body["manifest_sha256"].as_str(),
    ) else {
        return Ok(None);
    };
    let event = BackupEvent {
        id: row.text(0)?.into(),
        operation: operation.into(),
        manifest: manifest.into(),
    };
    if !is_digest(manifest) || Uuid::parse_str(operation).is_err() || rows.next()?.is_some() {
        return Ok(None);
    }
    Ok(Some(event))
}

pub(super) struct MediaGate;

impl MediaGate {
    pub(super) fn record(db: &Database<'_>, id: &str, project: &str, value: &Value) -> Result<()> {
        let deletion = value["kind"] == "ticket_object_delete";
        if deletion && value["state"] == "deleting" {
            return Err(refusal("deletion receipt is still deleting"));
        }
        if value["cause"] == "descriptor_page" || id.starts_with("ticket-byte-page:") {
            let page = Page::read(id, value)?;
            let parent = storage_job(db, page.parent)?
                .filter(|parent| {
                    parent["cause"] != "descriptor_page"
                        && !page.parent.starts_with("ticket-byte-page:")
                })
                .ok_or_else(|| refusal("unexplained parentless descriptor page"))?;
            if parent["project_id"] != project
                || parent["descriptor_page_generation"] != page.generation
            {
                return Err(refusal(
                    "page is outside the settled scoped parent or active generation",
                ));
            }
            return Ok(());
        }

        let objects = if deletion {
            value.get("objects").map(descriptor_objects).transpose()?
        } else {
            None
        };
        let media = value["cause"] == "media_round_delete";
        let paged = value.get("descriptor_page_generation").is_some();
        if !media && !paged {
            return Ok(());
        }
        if !deletion
            || !matches!(
                value["state"].as_str(),
                Some("pending" | "retained" | "completed" | "canceled")
            )
        {
            return Err(refusal("invalid settled deletion receipt"));
        }
        let objects =
            objects.ok_or_else(|| refusal("settled deletion receipt is missing objects"))?;
        if paged && !objects.is_empty() {
            return Err(refusal("paged deletion receipt contains inline objects"));
        }
        if !paged
            && (value.get("descriptor_page_prefix").is_some()
                || value.get("descriptor_count").is_some())
        {
            return Err(refusal("descriptor header is missing its page generation"));
        }
        let reply = if media {
            let audit = &value["deletion"];
            let kept = kept_count(audit)?;
            if kept > 0 {
                if !audit["kept_attachments"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
                {
                    return Err(refusal(
                        "kept attachment header contains both inline and paged data",
                    ));
                }
                validate_kept_extent(db, id, kept)?;
            }
            Some(media_receipt(db, id, project, value)?)
        } else {
            None
        };
        if paged {
            validate_descriptor_extent(db, id, project, value, reply.as_ref())?;
        } else {
            match reply {
                Some(FirstReply::Graph) if !objects.is_empty() => {
                    return Err(refusal(
                        "nonempty graph receipt requires active descriptor pages",
                    ));
                }
                Some(FirstReply::Graph) if value["media_graph_cleanup_state"] != "completed" => {
                    return Err(refusal(
                        "empty graph receipt requires completed initial cleanup state",
                    ));
                }
                Some(FirstReply::Inline(files)) if !same_descriptor_order(&files, objects) => {
                    return Err(refusal(
                        "media deletion first reply differs from receipt descriptors",
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn kept(db: &Database<'_>, key: &str, value: &Value) -> Result<()> {
        let (id, _) = kept_page(key, value)?;
        let parent = storage_job(db, id)?
            .filter(|parent| parent["cause"] == "media_round_delete")
            .ok_or_else(|| refusal("unexplained parentless kept-attachment page"))?;
        if kept_count(&parent["deletion"])? == 0 {
            return Err(refusal(
                "kept-attachment count differs from settled receipt",
            ));
        }
        Ok(())
    }
}

fn storage_job(db: &Database<'_>, id: &str) -> Result<Option<Value>> {
    let mut rows = db.query("SELECT data FROM records WHERE id=?1 AND type='storage_job'")?;
    rows.bind(1, id)?;
    rows.next()?.map(|row| parse(row.text(0)?)).transpose()
}

fn kept_page<'a>(key: &'a str, value: &Value) -> Result<(&'a str, usize)> {
    let (id, offset) = key
        .strip_prefix(KEPT)
        .and_then(|rest| rest.rsplit_once(':'))
        .ok_or_else(|| refusal("invalid kept-attachment page key"))?;
    let offset: usize = offset.parse()?;
    let items = value
        .as_array()
        .ok_or_else(|| refusal("kept-attachment page must be an array"))?;
    if id.is_empty()
        || key != format!("{KEPT}{id}:{offset:08}")
        || items.is_empty()
        || items.len() > 64
        || !items.iter().all(Value::is_object)
    {
        return Err(refusal("invalid kept-attachment page"));
    }
    Ok((id, items.len()))
}

fn kept_count(audit: &Value) -> Result<usize> {
    audit
        .get("kept_attachment_count")
        .map(|_| count(audit, "kept_attachment_count"))
        .transpose()
        .map(Option::unwrap_or_default)
}

fn validate_kept_extent(db: &Database<'_>, id: &str, expected: usize) -> Result<()> {
    let prefix = format!("{KEPT}{id}:");
    let mut rows =
        db.query("SELECT key,value FROM metadata WHERE key>=?1 AND key<?2 ORDER BY key")?;
    rows.bind(1, &prefix)?;
    rows.bind(2, &format!("{prefix}~"))?;
    let mut next = 0_usize;
    while let Some(row) = rows.next()? {
        let key = row.text(0)?;
        if key != format!("{prefix}{next:08}") {
            return Err(scoped(
                "metadata",
                key,
                "non-contiguous kept-attachment page",
            ));
        }
        let (_, len) = kept_page(key, &parse(row.text(1)?)?)?;
        next = next
            .checked_add(len)
            .ok_or_else(|| refusal("kept-attachment count overflow"))?;
    }
    if next != expected {
        return Err(refusal(
            "missing active descriptor or kept-attachment pages",
        ));
    }
    Ok(())
}

struct Page<'a> {
    parent: &'a str,
    generation: &'a str,
    offset: usize,
    objects: &'a [Value],
    has_initial_files: bool,
}

impl<'a> Page<'a> {
    fn read(id: &str, value: &'a Value) -> Result<Self> {
        let objects = descriptor_objects(&value["objects"])?;
        if value["kind"] != "ticket_object_delete"
            || value["cause"] != "descriptor_page"
            || value["state"] != "descriptor_page"
            || objects.is_empty()
            || objects.len() > 512
        {
            return Err(refusal("invalid descriptor page"));
        }
        let initial = value.get("media_initial_files");
        if let Some(initial) = initial {
            let files = initial
                .as_array()
                .ok_or_else(|| refusal("invalid initial media files"))?;
            validate_first_reply_files(files)?;
            if !same_descriptor_order(files, objects) {
                return Err(refusal("initial media files differ from descriptor order"));
            }
        }
        let parent = required(value, "page_parent")?;
        let generation = required(value, "page_generation")?;
        let offset = count(value, "page_offset")?;
        if id != format!("{}{offset:016x}", prefix(parent, generation)) {
            return Err(refusal(
                "descriptor page ID disagrees with its parent, generation or offset",
            ));
        }
        Ok(Self {
            parent,
            generation,
            offset,
            objects,
            has_initial_files: initial.is_some(),
        })
    }
}

fn validate_descriptor_extent(
    db: &Database<'_>,
    id: &str,
    project: &str,
    value: &Value,
    reply: Option<&FirstReply>,
) -> Result<()> {
    let generation = required(value, "descriptor_page_generation")?;
    let prefix = prefix(id, generation);
    if value["descriptor_page_prefix"] != prefix {
        return Err(refusal("invalid activated descriptor prefix"));
    }
    let count = count(value, "descriptor_count")?;
    if count == 0 {
        return Err(refusal("active descriptor generation is empty"));
    }
    let mut rows = db.query(
        "SELECT id,project_id,data FROM records WHERE id>=?1 AND id<?2 AND type='storage_job' ORDER BY id",
    )?;
    rows.bind(1, &prefix)?;
    rows.bind(2, &format!("{prefix}~"))?;
    let mut next = 0_usize;
    while let Some(row) = rows.next()? {
        let key = row.text(0)?;
        let data = parse(row.text(2)?)?;
        let page = Page::read(key, &data)
            .map_err(|error| scoped("storage_job", key, &public_error(error.as_ref())))?;
        if row.maybe_text(1)? != Some(project)
            || page.parent != id
            || page.generation != generation
            || page.offset != next
        {
            return Err(scoped(
                "storage_job",
                key,
                "page is outside the settled scoped parent or active generation",
            ));
        }
        if matches!(reply, Some(FirstReply::Graph)) && !page.has_initial_files {
            return Err(scoped(
                "storage_job",
                key,
                "media graph descriptor page lacks initial files",
            ));
        }
        let end = next
            .checked_add(page.objects.len())
            .ok_or_else(|| refusal("descriptor count overflow"))?;
        if let Some(FirstReply::Inline(files)) = reply
            && !files
                .get(next..end)
                .is_some_and(|files| same_descriptor_order(files, page.objects))
        {
            return Err(scoped(
                "storage_job",
                key,
                "media deletion first reply differs from active descriptor pages",
            ));
        }
        next = end;
    }
    if next == 0 && count != 0 {
        return Err(refusal("missing active descriptor pages"));
    }
    if next != count {
        return Err(refusal("descriptor count differs from settled receipt"));
    }
    if let Some(FirstReply::Inline(files)) = reply
        && files.len() != next
    {
        return Err(refusal(
            "media deletion first reply differs from active descriptor pages",
        ));
    }
    Ok(())
}

fn prefix(id: &str, generation: &str) -> String {
    format!("ticket-byte-page:{}:{generation}:", sha256(id.as_bytes()))
}

enum FirstReply {
    Graph,
    Inline(Vec<Value>),
    Retired,
}

fn media_receipt(db: &Database<'_>, id: &str, project: &str, value: &Value) -> Result<FirstReply> {
    let round = required(value, "round_id")?;
    let audit = &value["deletion"];
    if audit["project_id"] != project
        || audit["round_id"] != round
        || audit["deleted"] != true
        || value.get("task_id").is_some_and(|task| task != round)
    {
        return Err(refusal(
            "media deletion audit does not name its exact round and project",
        ));
    }
    let principal = required(value, "parent_principal")?;
    let command = required(value, "parent_command_id")?;
    let digest = required(value, "intent_digest")?;
    if !is_digest(digest) || Uuid::parse_str(command).is_err() {
        return Err(refusal("invalid deletion command identity"));
    }
    let Some((saved_digest, mut receipt)) = command_receipt(db, principal, command)? else {
        return Err(refusal("missing committed media deletion command"));
    };
    if saved_digest != digest {
        return Err(refusal("media deletion command digest disagrees"));
    }
    let retired = is_pruned(&receipt);
    let graph_state = value.get("media_graph_cleanup_state");
    if graph_state.is_some_and(|state| !is_initial_cleanup_state(state)) {
        return Err(refusal(
            "media graph first reply lacks its original cleanup state",
        ));
    }
    let reply = if receipt.get("data").is_some() {
        &mut receipt["data"]
    } else {
        &mut receipt
    };
    if reply["_media_deletion_receipt"] == id
        && reply["project_id"] == project
        && reply["round_id"] == round
    {
        if graph_state.is_none() {
            return Err(refusal(
                "media graph first reply lacks its original cleanup state",
            ));
        }
        return Ok(FirstReply::Graph);
    }
    if graph_state.is_none()
        && reply["byte_deletion_receipt_id"] == id
        && let Some(reply) = reply.as_object_mut()
    {
        return inline_first_reply(reply, value);
    }
    if retired {
        let mut rows = db.query("SELECT data FROM events WHERE project_id=?1 AND entity_id=?2 AND actor=?3 AND kind='media_round_deleted'")?;
        rows.bind(1, project)?;
        rows.bind(2, round)?;
        rows.bind(3, principal)?;
        while let Some(row) = rows.next()? {
            if parse(row.text(0)?)? == *audit {
                // Retirement drops the command body. The receipt still identifies
                // a graph whose pages must retain the original first reply.
                return Ok(if graph_state.is_some() {
                    FirstReply::Graph
                } else {
                    FirstReply::Retired
                });
            }
        }
    }
    Err(refusal(
        "media deletion first reply or retired command lacks exact scoped commit evidence",
    ))
}

fn inline_first_reply(reply: &mut Map<String, Value>, receipt: &Value) -> Result<FirstReply> {
    let cleanup_state = reply
        .remove("cleanup_state")
        .filter(is_initial_cleanup_state)
        .ok_or_else(|| refusal("media deletion first reply lacks its original cleanup state"))?;
    let Some(Value::Array(files)) = reply.remove("files") else {
        return Err(refusal("missing media deletion first reply files"));
    };
    reply.remove("byte_deletion_receipt_id");

    // Swift copies the audit verbatim and adds an empty kept list only when the key is absent.
    let audit = &receipt["deletion"];
    let mismatch = || refusal("media deletion first reply differs from receipt audit");
    let kept = reply
        .get("kept_attachments")
        .and_then(Value::as_array)
        .ok_or_else(mismatch)?;
    if kept.is_empty() && audit.get("kept_attachments").is_none() {
        reply.remove("kept_attachments");
    }
    if !reply.get("counts").is_some_and(Value::is_object) || audit.as_object() != Some(reply) {
        return Err(mismatch());
    }

    validate_first_reply_files(&files)?;
    // Revision one still holds the state copied by Swift. Later cleanup can change it.
    // Swift's initial plan has no last_failure, so pending descriptors yield pending_cleanup.
    let has_pending_file = files
        .iter()
        .any(|file| file["status"] == "held" && file["reason"] == "pending_cleanup");
    if (receipt["revision"] == 1 && cleanup_state != receipt["state"])
        || ((cleanup_state == "pending") != has_pending_file)
    {
        return Err(refusal(
            "media deletion first reply has a different initial cleanup state",
        ));
    }
    Ok(FirstReply::Inline(files))
}

fn is_initial_cleanup_state(value: &Value) -> bool {
    matches!(value.as_str(), Some("pending" | "completed"))
}

fn validate_first_reply_files(files: &[Value]) -> Result<()> {
    for file in files {
        let error = || refusal("invalid media deletion first reply file");
        let reason = file["reason"].as_str().ok_or_else(error)?;
        let reasons = file["reasons"].as_array().ok_or_else(error)?;
        if !matches!(file["status"].as_str(), Some("kept" | "held" | "moved"))
            || !file.get("representation").is_some_and(Value::is_string)
            || reasons.first().and_then(Value::as_str) != Some(reason)
            || !reasons.iter().all(Value::is_string)
        {
            return Err(error());
        }
    }
    Ok(())
}

fn descriptor_objects(value: &Value) -> Result<&[Value]> {
    let objects = value
        .as_array()
        .ok_or_else(|| refusal("missing deletion descriptors"))?;
    for object in objects {
        if !object.is_object() || representation(object).is_none() {
            return Err(refusal("invalid deletion descriptor"));
        }
        match object.get("relative_path") {
            Some(path) => validate_path(path, "relative_path")?,
            // Swift records unavailable and external objects without a locator.
            None if object["state"] == "retained" => (),
            None => return Err(refusal("missing descriptor relative_path")),
        }
        for field in ["capture_path", "cache_path"] {
            if let Some(path) = object.get(field) {
                validate_path(path, field)?;
            }
        }
    }
    Ok(objects)
}

fn validate_path(value: &Value, field: &str) -> Result<()> {
    let error = || refusal(format!("unsafe descriptor {field}"));
    let path = value
        .as_str()
        .filter(|path| !path.is_empty())
        .ok_or_else(error)?;
    parts(path).map_err(|_| error())?;
    Ok(())
}

fn representation(value: &Value) -> Option<&str> {
    match value.get("representation") {
        Some(value) => value.as_str().filter(|value| !value.is_empty()),
        None => Some("original"),
    }
}

fn same_descriptor_order(files: &[Value], objects: &[Value]) -> bool {
    files.len() == objects.len()
        && files.iter().zip(objects).all(|(file, object)| {
            file.is_object()
                && file.get("relative_path") == object.get("relative_path")
                && representation(file) == representation(object)
        })
}

fn count(value: &Value, field: &str) -> Result<usize> {
    value[field]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| refusal(format!("invalid {field}")))
}

fn required<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| refusal(format!("missing {field}")))
}
