//! Wire-level attachment selectors, lease error enrichment, and external-reference framing.

pub mod client;
mod external;
mod lease;

pub use external::{
    WORKSPACE_ADAPTED, describe_attachment, describe_project_files, stage_refusal_detail,
};
pub use lease::{
    LeaseSelector, check_lease_bounds, enrich_transfer_unavailable, lease_refusal_details,
    transfer_header_mismatch,
};
use external::{REPORT_HELP, REPORT_LIMIT};
use serde_json::{Map, Value, json};

#[derive(Debug, PartialEq)]
pub enum AssetSource {
    Workspace(String),
    AttemptEvidence { task_id: String, attempt_id: String, path: String },
    Report(String),
}

pub enum AssetWireError {
    Code(&'static str),
    Detailed { code: &'static str, message: String, details: Value },
}

fn detailed_stage_error(code: &'static str) -> AssetWireError {
    match stage_refusal_detail(code) {
        Some((code, message, details)) => AssetWireError::Detailed { code, message, details },
        None => AssetWireError::Code(code),
    }
}

fn report_error(code: &'static str) -> AssetWireError {
    AssetWireError::Detailed {
        code,
        message: REPORT_HELP.into(),
        details: json!({"reason":"invalid_report","report_max_bytes":REPORT_LIMIT}),
    }
}

pub fn take_source_wire(
    args: &mut Map<String, Value>,
    attachment: bool,
) -> Result<(AssetSource, String), AssetWireError> {
    let path = args.remove("path");
    let source = args.remove("source");
    let selection = match (attachment, path, source) {
        (true, Some(Value::String(path)), None) => workspace_or_evidence(path, args)?,
        (false, Some(Value::String(path)), None) => workspace_source(path)?,
        (true, None, Some(Value::Object(mut fields))) => take_source_object(&mut fields, args)?,
        _ => return Err(AssetWireError::Code("INVALID_INPUT")),
    };
    if args.remove("mode").is_some_and(|mode| mode != "managed") {
        return Err(AssetWireError::Code("FILE_ACCESS_REQUIRED"));
    }
    let name = take_name(args.remove("name"), &selection)?;
    Ok((selection, name))
}

pub fn take_external_source_wire(
    args: &mut Map<String, Value>,
) -> Result<(String, String), AssetWireError> {
    if args.remove("mode").as_ref().and_then(Value::as_str) != Some("external_reference") {
        return Err(AssetWireError::Code("INVALID_INPUT"));
    }
    let path = match (args.remove("path"), args.remove("source")) {
        (Some(Value::String(path)), None) => path,
        (None, Some(Value::Object(mut fields))) if fields.len() == 2 => {
            if fields.remove("kind").as_ref().and_then(Value::as_str) != Some("workspace_file") {
                return Err(AssetWireError::Code("INVALID_INPUT"));
            }
            take_string(fields.remove("path"))?
        }
        _ => return Err(AssetWireError::Code("INVALID_INPUT")),
    };
    let AssetSource::Workspace(path) = workspace_source(path)? else {
        return Err(AssetWireError::Code("INVALID_INPUT"));
    };
    if path.starts_with('/') && path.contains("/checklist-evidence/") {
        return Err(detailed_stage_error("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    let name = take_name(args.remove("name"), &AssetSource::Workspace(path.clone()))?;
    Ok((path, name))
}

fn take_source_object(
    fields: &mut Map<String, Value>,
    args: &Map<String, Value>,
) -> Result<AssetSource, AssetWireError> {
    match fields.remove("kind").as_ref().and_then(Value::as_str) {
        Some("workspace_file") if fields.len() == 1 => {
            workspace_or_evidence(take_string(fields.remove("path"))?, args)
        }
        Some("report_text") if fields.len() == 1 => report_source(fields.remove("text"), args),
        Some("attempt_evidence") if fields.len() == 3 => attempt_evidence(fields, args),
        _ => Err(AssetWireError::Code("INVALID_INPUT")),
    }
}

fn attempt_evidence(
    fields: &mut Map<String, Value>,
    args: &Map<String, Value>,
) -> Result<AssetSource, AssetWireError> {
    let task_id = take_string(fields.remove("task_id"))?;
    let attempt_id = take_string(fields.remove("attempt_id"))?;
    let path = take_string(fields.remove("path"))?;
    if !valid_segment(&task_id) || !valid_segment(&attempt_id) || bad_path(&path) {
        return Err(AssetWireError::Code("INVALID_INPUT"));
    }
    if args.get("task_id").and_then(Value::as_str).is_some_and(|t| t != task_id) {
        return Err(AssetWireError::Code("INVALID_INPUT"));
    }
    if path == "scratch" || path.starts_with("scratch/") || path.contains("/scratch/") {
        return Err(detailed_stage_error("SCRATCH_EVIDENCE_REFUSED"));
    }
    Ok(AssetSource::AttemptEvidence { task_id, attempt_id, path })
}

fn workspace_or_evidence(
    path: String,
    args: &Map<String, Value>,
) -> Result<AssetSource, AssetWireError> {
    if bad_path(&path) {
        return Err(AssetWireError::Code("INVALID_INPUT"));
    }
    let Some((_, rest)) = path.starts_with('/').then(|| path.split_once("/checklist-evidence/")).flatten() else {
        return Ok(AssetSource::Workspace(path));
    };
    let mut parts = rest.splitn(4, '/');
    let (Some(task_id), Some(attempt_id), Some(bucket), Some(rel)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Ok(AssetSource::Workspace(path));
    };
    if !valid_segment(task_id) || !valid_segment(attempt_id) {
        return Ok(AssetSource::Workspace(path));
    }
    if bucket == "scratch" {
        return Err(detailed_stage_error("SCRATCH_EVIDENCE_REFUSED"));
    }
    if bucket != "evidence" || rel.is_empty() {
        return Ok(AssetSource::Workspace(path));
    }
    if args.get("task_id").and_then(Value::as_str).is_some_and(|t| t != task_id) {
        return Err(AssetWireError::Code("INVALID_INPUT"));
    }
    Ok(AssetSource::AttemptEvidence {
        task_id: task_id.into(),
        attempt_id: attempt_id.into(),
        path: rel.into(),
    })
}

fn valid_segment(raw: &str) -> bool {
    !raw.is_empty() && raw.len() <= 128 && raw != "." && raw != ".."
        && raw.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
fn bad_path(path: &str) -> bool {
    path.is_empty() || path.len() > 4000 || path.chars().any(char::is_control)
}
fn take_name(name: Option<Value>, selection: &AssetSource) -> Result<String, AssetWireError> {
    let name = match (name, selection) {
        (Some(Value::String(name)), _) => name,
        (None, AssetSource::Workspace(path) | AssetSource::AttemptEvidence { path, .. }) =>
            path.rsplit('/').next().unwrap_or("").into(),
        _ => return Err(AssetWireError::Code("INVALID_INPUT")),
    };
    if name.is_empty() || name.len() > 255 || name.contains(['/', '\\', '%']) || name.chars().any(char::is_control) {
        return Err(AssetWireError::Code("INVALID_INPUT"));
    }
    Ok(name)
}
fn take_string(value: Option<Value>) -> Result<String, AssetWireError> {
    match value {
        Some(Value::String(value)) => Ok(value),
        _ => Err(AssetWireError::Code("INVALID_INPUT")),
    }
}
fn workspace_source(path: String) -> Result<AssetSource, AssetWireError> {
    if bad_path(&path) { return Err(AssetWireError::Code("INVALID_INPUT")); }
    Ok(AssetSource::Workspace(path))
}
fn report_source(value: Option<Value>, args: &Map<String, Value>) -> Result<AssetSource, AssetWireError> {
    let text = take_string(value).map_err(|_| report_error("INVALID_INPUT"))?;
    if text.len() > REPORT_LIMIT { return Err(report_error("FILE_TOO_LARGE")); }
    if text.is_empty() || text.contains('\0') || !args.contains_key("name") || !args.contains_key("expected_sha256") {
        return Err(report_error("INVALID_INPUT"));
    }
    Ok(AssetSource::Report(text))
}
