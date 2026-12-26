//! Wire-level attachment selectors, lease error enrichment, and external-reference framing.

pub mod client;
mod external;
mod lease;

use external::{REPORT_HELP, REPORT_LIMIT};
pub use external::{
    WORKSPACE_ADAPTED, describe_attachment, describe_project_files, stage_refusal_detail,
};
pub use lease::{
    LeaseSelector, check_lease_bounds, enrich_transfer_unavailable, lease_refusal_details,
    transfer_header_mismatch,
};
use serde_json::{Map, Value, json};

#[derive(Debug, PartialEq)]
pub enum AssetSource {
    Workspace(String),
    AttemptEvidence {
        task_id: String,
        attempt_id: String,
        path: String,
    },
    Report(String),
}

pub enum AssetWireError {
    Code(&'static str),
    Detailed {
        code: &'static str,
        message: String,
        details: Value,
    },
}

const PATH: &str = "a path of 1 to 4,000 bytes without control characters";
const NAME: &str = "a file name of 1 to 255 bytes without /, \\, % or control characters";
const SOURCE: &str = "either path, or source of kind workspace_file (path), attempt_evidence (task_id, attempt_id, path) or report_text (text)";
pub const TICKET: &str =
    "an exact ticket key in this project or the internal task ID from the claim";

/// An `INVALID_INPUT` refusal in the server's form: the argument and what it takes.
pub fn invalid_field(field: &str, expected: &str) -> AssetWireError {
    AssetWireError::Detailed {
        code: "INVALID_INPUT",
        message: format!("Use {expected} for {field}."),
        details: json!({"field":field,"expected":expected}),
    }
}

/// Refuse an object that holds a field outside `allowed`.
pub fn only_fields(
    at: &str,
    fields: &Map<String, Value>,
    allowed: &[&str],
) -> Result<(), AssetWireError> {
    if fields.keys().all(|key| allowed.contains(&key.as_str())) {
        return Ok(());
    }
    Err(invalid_field(
        at,
        &format!("only the fields {}", allowed.join(", ")),
    ))
}

fn detailed_stage_error(code: &'static str) -> AssetWireError {
    match stage_refusal_detail(code) {
        Some((code, message, details)) => AssetWireError::Detailed {
            code,
            message,
            details,
        },
        None => AssetWireError::Code(code),
    }
}

fn report_error(code: &'static str, field: &str, expected: &str) -> AssetWireError {
    AssetWireError::Detailed {
        code,
        message: REPORT_HELP.into(),
        details: json!({"reason":"invalid_report","report_max_bytes":REPORT_LIMIT,"field":field,"expected":expected}),
    }
}

pub fn take_source_wire(
    args: &mut Map<String, Value>,
) -> Result<(AssetSource, String), AssetWireError> {
    let selection = match (args.remove("path"), args.remove("source")) {
        (Some(path), None) => workspace_or_evidence(take_path("path", Some(path))?)?,
        (None, Some(Value::Object(mut fields))) => take_source_object(&mut fields, args)?,
        _ => return Err(invalid_field("source", SOURCE)),
    };
    if args.remove("mode").is_some_and(|mode| mode != "managed") {
        return Err(AssetWireError::Code("FILE_ACCESS_REQUIRED"));
    }
    let path = match &selection {
        AssetSource::Workspace(path) | AssetSource::AttemptEvidence { path, .. } => path,
        AssetSource::Report(_) => "",
    };
    let name = take_name(args.remove("name"), path)?;
    Ok((selection, name))
}

/// One workspace file for a tool without a `name` argument: the path gives the name.
pub fn take_workspace_file(
    field: &str,
    path: Option<Value>,
) -> Result<(String, String), AssetWireError> {
    let path = take_path(field, path)?;
    let name = take_name(None, &path)
        .map_err(|_| invalid_field(field, &format!("a path that ends in {NAME}")))?;
    Ok((path, name))
}

pub fn take_external_source_wire(
    args: &mut Map<String, Value>,
) -> Result<(String, String), AssetWireError> {
    if args
        .remove("mode")
        .is_none_or(|mode| mode != "external_reference")
    {
        return Err(invalid_field("mode", "external_reference"));
    }
    let path = match (args.remove("path"), args.remove("source")) {
        (Some(path), None) => take_path("path", Some(path))?,
        (None, Some(Value::Object(mut fields)))
            if fields.len() == 2
                && fields
                    .get("kind")
                    .is_some_and(|kind| kind == "workspace_file") =>
        {
            take_path("source.path", fields.remove("path"))?
        }
        _ => {
            return Err(invalid_field(
                "source",
                "either path, or source with only kind=workspace_file and path",
            ));
        }
    };
    if path.starts_with('/') && path.contains("/checklist-evidence/") {
        return Err(detailed_stage_error("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    let name = take_name(args.remove("name"), &path)?;
    Ok((path, name))
}

fn take_source_object(
    fields: &mut Map<String, Value>,
    args: &Map<String, Value>,
) -> Result<AssetSource, AssetWireError> {
    match fields.remove("kind").as_ref().and_then(Value::as_str) {
        Some("workspace_file") if fields.len() == 1 => {
            workspace_or_evidence(take_path("source.path", fields.remove("path"))?)
        }
        Some("report_text") if fields.len() == 1 => report_source(fields.remove("text"), args),
        Some("attempt_evidence") if fields.len() == 3 => attempt_evidence(fields),
        _ => Err(invalid_field("source", SOURCE)),
    }
}

fn attempt_evidence(fields: &mut Map<String, Value>) -> Result<AssetSource, AssetWireError> {
    let mut id = |key: &str| match fields.remove(key) {
        Some(Value::String(id)) if valid_segment(&id) => Ok(id),
        _ => Err(invalid_field(
            &format!("source.{key}"),
            "the internal ID from evidence_workspace of the claim",
        )),
    };
    let (task_id, attempt_id) = (id("task_id")?, id("attempt_id")?);
    let path = take_path("source.path", fields.remove("path"))?;
    if path == "scratch" || path.starts_with("scratch/") || path.contains("/scratch/") {
        return Err(detailed_stage_error("SCRATCH_EVIDENCE_REFUSED"));
    }
    Ok(AssetSource::AttemptEvidence {
        task_id,
        attempt_id,
        path,
    })
}

fn workspace_or_evidence(path: String) -> Result<AssetSource, AssetWireError> {
    let Some((_, rest)) = path
        .starts_with('/')
        .then(|| path.split_once("/checklist-evidence/"))
        .flatten()
    else {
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
    Ok(AssetSource::AttemptEvidence {
        task_id: task_id.into(),
        attempt_id: attempt_id.into(),
        path: rel.into(),
    })
}

fn valid_segment(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && raw != "."
        && raw != ".."
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
fn take_path(field: &str, path: Option<Value>) -> Result<String, AssetWireError> {
    match path {
        Some(Value::String(path))
            if !path.is_empty() && path.len() <= 4000 && !path.chars().any(char::is_control) =>
        {
            Ok(path)
        }
        _ => Err(invalid_field(field, PATH)),
    }
}
fn take_name(name: Option<Value>, path: &str) -> Result<String, AssetWireError> {
    let name = name.unwrap_or_else(|| path.rsplit('/').next().into());
    name.as_str()
        .filter(|name| {
            !name.is_empty()
                && name.len() <= 255
                && !name.contains(['/', '\\', '%'])
                && !name.chars().any(char::is_control)
        })
        .map(str::to_owned)
        .ok_or_else(|| invalid_field("name", NAME))
}
fn report_source(
    value: Option<Value>,
    args: &Map<String, Value>,
) -> Result<AssetSource, AssetWireError> {
    let expected = "1 to 65,536 UTF-8 bytes without a NUL character";
    let Some(Value::String(text)) = value.filter(|text| {
        text.as_str()
            .is_some_and(|text| !text.is_empty() && !text.contains('\0'))
    }) else {
        return Err(report_error("INVALID_INPUT", "source.text", expected));
    };
    if text.len() > REPORT_LIMIT {
        return Err(report_error("FILE_TOO_LARGE", "source.text", expected));
    }
    for (field, expected) in [("name", NAME), ("expected_sha256", client::SHA256)] {
        if !args.contains_key(field) {
            return Err(report_error("INVALID_INPUT", field, expected));
        }
    }
    Ok(AssetSource::Report(text))
}
