//! Match managed attachment retries to durable command receipts.

use checklist_client_transport::{
    mcp::{asset_input::LocalInput, intent::ToolIntent},
    source::failure::{CaptureFailure, invalid_field, refusal},
};
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use uuid::Uuid;

/// A committed attachment only needs a local digest check. A resumable one
/// also has an upload that must be reused for the original command.
pub struct Recovery<'a> {
    pub sha: Option<&'a str>,
    pub staged: Option<(&'a str, Digest)>,
}

/// Return no recovery for a receipt that should be passed through unchanged.
pub fn recovery<'a>(
    local: &LocalInput,
    intent: &ToolIntent,
    result: &'a Value,
) -> Result<Option<Recovery<'a>>, CaptureFailure> {
    let data = &result["structuredContent"];
    let failed = result["isError"] == true;
    if !failed && data["command_outcome"] == "succeeded" {
        return committed(local, intent, data).map(Some);
    }
    if failed
        && data["error"]["code"] == "OPERATION_INTERRUPTED"
        && let Some(record) = resumable_recovery(data)
    {
        return resumed(local, intent, record).map(Some);
    }
    Ok(None)
}

fn resumable_recovery(data: &Value) -> Option<&Value> {
    let ar = data
        .get("attachment_recovery")
        .or_else(|| data["error"]["details"].get("attachment_recovery"))?;
    (ar["resumable"] == true && ar["resume_stage"] == "unstarted").then_some(ar)
}

fn committed<'a>(
    local: &LocalInput,
    intent: &ToolIntent,
    data: &'a Value,
) -> Result<Recovery<'a>, CaptureFailure> {
    let (committed, record) = (&data["data"], &data["attachment_recovery"]);
    if committed["project_id"]
        .as_str()
        .is_some_and(|p| p != local.project)
    {
        return Err(refusal("IDEMPOTENCY_CONFLICT"));
    }
    let field = |name: &str| record[name].as_str().or_else(|| committed[name].as_str());
    let sha = committed["sha256"]
        .as_str()
        .or_else(|| record["expected_sha256"].as_str());
    validate_fields(
        local,
        intent,
        ExpectedFields {
            task_id: field("task_id"),
            task_key: field("task_key"),
            name: field("name"),
            desc: field("description"),
            sha,
        },
        false,
    )?;
    Ok(Recovery { sha, staged: None })
}

fn resumed<'a>(
    local: &LocalInput,
    intent: &ToolIntent,
    ar: &'a Value,
) -> Result<Recovery<'a>, CaptureFailure> {
    let (upload, task, name, sha, digest) = parse_recovery_fields(ar).ok_or_else(|| {
        invalid_field(
            "command_id",
            "a command with a complete upload record, or omit it for a new command",
        )
    })?;
    let (task_key, desc) = (
        ar["task_key"].as_str(),
        ar.get("description").and_then(Value::as_str),
    );
    validate_fields(
        local,
        intent,
        ExpectedFields {
            task_id: Some(task),
            task_key,
            name: Some(name),
            desc,
            sha: Some(sha),
        },
        true,
    )?;
    Ok(Recovery {
        sha: Some(sha),
        staged: Some((upload, digest)),
    })
}

fn parse_recovery_fields(ar: &Value) -> Option<(&str, &str, &str, &str, Digest)> {
    let upload = ar["staged_upload"].as_str()?;
    if Uuid::parse_str(upload).ok().is_none_or(|u| u.is_nil()) {
        return None;
    }
    let (task, name, sha) = (
        ar["task_id"].as_str()?,
        ar["name"].as_str()?,
        ar["expected_sha256"].as_str()?,
    );
    let digest: Digest = serde_json::from_value(json!(sha)).ok()?;
    Some((upload, task, name, sha, digest))
}

struct ExpectedFields<'a> {
    task_id: Option<&'a str>,
    task_key: Option<&'a str>,
    name: Option<&'a str>,
    desc: Option<&'a str>,
    sha: Option<&'a str>,
}

fn validate_fields(
    local: &LocalInput,
    intent: &ToolIntent,
    ExpectedFields {
        task_id,
        task_key,
        name,
        desc,
        sha,
    }: ExpectedFields<'_>,
    strict_desc: bool,
) -> Result<(), CaptureFailure> {
    let task_mismatch = (task_id.is_some() || task_key.is_some())
        && local
            .task
            .as_deref()
            .is_none_or(|t| Some(t) != task_id && Some(t) != task_key);
    if task_mismatch || name.is_some_and(|n| local.name != n) {
        return Err(refusal("IDEMPOTENCY_CONFLICT"));
    }
    let description = intent
        .logical_args
        .get("description")
        .and_then(Value::as_str);
    let expected_sha = intent
        .logical_args
        .get("expected_sha256")
        .and_then(Value::as_str);
    if (strict_desc || description.is_some()) && description != desc {
        return Err(refusal("IDEMPOTENCY_CONFLICT"));
    }
    if let (Some(expected), Some(actual)) = (expected_sha, sha)
        && expected != actual
    {
        return Err(refusal("IDEMPOTENCY_CONFLICT"));
    }
    Ok(())
}
