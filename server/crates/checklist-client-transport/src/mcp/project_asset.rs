use super::asset_input::Asset;
use crate::source::failure::{CaptureFailure, invalid_field};
use checklist_domain::{
    evidence_wire::{only_fields, take_workspace_file},
    media_intake::MAX_ROWS,
};
use serde_json::{Map, Value};

pub struct WorkspaceFile {
    pub path: String,
    pub name: String,
}

pub(super) fn local_call(name: &str, args: &Value) -> Option<Asset> {
    match name {
        "media_intake_preview"
            if args["sources"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row.get("path").is_some())) =>
        {
            Some(Asset::Media)
        }
        "import_preview" if args.get("path").is_some() => Some(Asset::ImportPreview),
        "import_commit" if args.get("path").is_some() => Some(Asset::ImportCommit),
        _ => None,
    }
}

pub fn take_media_files(
    args: &mut Map<String, Value>,
    placeholder: &Value,
) -> Result<Vec<(usize, WorkspaceFile)>, CaptureFailure> {
    let allowed = ["project_id", "round_id", "sources", "mapping"];
    only_fields("arguments", args, &allowed)?;
    let rows = args.get_mut("sources").and_then(Value::as_array_mut);
    let rows = rows
        .filter(|rows| !rows.is_empty() && rows.len() <= MAX_ROWS)
        .ok_or_else(|| invalid_field("sources", &format!("an array of 1 to {MAX_ROWS} objects")))?;
    let mut files = Vec::new();
    for (index, row) in rows.iter_mut().enumerate() {
        if let Some(file) = take_media_file(&format!("sources[{index}]"), row, placeholder)? {
            files.push((index, file));
        }
    }
    Ok(files)
}

fn take_media_file(
    at: &str,
    row: &mut Value,
    placeholder: &Value,
) -> Result<Option<WorkspaceFile>, CaptureFailure> {
    let fields = row
        .as_object_mut()
        .ok_or_else(|| invalid_field(at, "an object with path or object_id"))?;
    if !fields.contains_key("path") {
        return Ok(None);
    }
    only_fields(at, fields, &["path", "columns"])?;
    let file = workspace_file(&format!("{at}.path"), fields.remove("path"))?;
    fields.insert("object_id".into(), placeholder.clone());
    Ok(Some(file))
}

pub fn take_import_file(args: &mut Map<String, Value>) -> Result<WorkspaceFile, CaptureFailure> {
    let allowed = [
        "path",
        "project_id",
        "source_format",
        "source_namespace",
        "epic_id",
        "expected_revision",
        "preview_digest",
    ];
    only_fields("arguments", args, &allowed)?;
    workspace_file("path", args.remove("path"))
}

fn workspace_file(field: &str, path: Option<Value>) -> Result<WorkspaceFile, CaptureFailure> {
    let (path, name) = take_workspace_file(field, path)?;
    Ok(WorkspaceFile { path, name })
}
