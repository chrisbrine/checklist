use super::super::super::{
    Result,
    capture::is_digest,
    projection::{is_pruned, parse},
    refusal,
    sqlite::Database,
};
use super::super::{operations::command_receipt, required};
use serde_json::{Map, Value};
use uuid::Uuid;

pub(super) enum FirstReply {
    Graph,
    Inline(Vec<Value>),
    Retired,
}

pub(super) fn media_receipt(
    db: &Database<'_>,
    id: &str,
    project: &str,
    value: &Value,
) -> Result<FirstReply> {
    let round = required(value, "round_id")?;
    let audit = &value["deletion"];
    validate_media_audit(value, project, round, audit)?;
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
    if retired && has_retired_audit(db, principal, project, round, audit)? {
        // Retirement drops the command body. The receipt still identifies
        // a graph whose pages must retain the original first reply.
        return Ok(if graph_state.is_some() {
            FirstReply::Graph
        } else {
            FirstReply::Retired
        });
    }
    Err(refusal(
        "media deletion first reply or retired command lacks exact scoped commit evidence",
    ))
}

fn validate_media_audit(value: &Value, project: &str, round: &str, audit: &Value) -> Result<()> {
    if audit["project_id"] != project
        || audit["round_id"] != round
        || audit["deleted"] != true
        || value.get("task_id").is_some_and(|task| task != round)
    {
        return Err(refusal(
            "media deletion audit does not name its exact round and project",
        ));
    }
    Ok(())
}

fn has_retired_audit(
    db: &Database<'_>,
    principal: &str,
    project: &str,
    round: &str,
    audit: &Value,
) -> Result<bool> {
    let mut rows = db.query("SELECT data FROM events WHERE project_id=?1 AND entity_id=?2 AND actor=?3 AND kind='media_round_deleted'")?;
    rows.bind(1, project)?;
    rows.bind(2, round)?;
    rows.bind(3, principal)?;
    while let Some(row) = rows.next()? {
        if parse(row.text(0)?)? == *audit {
            return Ok(true);
        }
    }
    Ok(false)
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

    // Pre-CL-450 Swift copied the audit as stored. Later Swift adds an empty
    // kept list when reading one of those older audits.
    let audit = &receipt["deletion"];
    let mismatch = || refusal("media deletion first reply differs from receipt audit");
    match (audit.get("kept_attachments"), reply.get("kept_attachments")) {
        (None, None) | (Some(Value::Array(_)), Some(Value::Array(_))) => {}
        (None, Some(Value::Array(kept))) if kept.is_empty() => {
            reply.remove("kept_attachments");
        }
        _ => return Err(mismatch()),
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

pub(super) fn validate_first_reply_files(files: &[Value]) -> Result<()> {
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
