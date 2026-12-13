use super::{
    asset::{AssetSource, take_source},
    asset_input::Asset,
};
use crate::source::failure::{CaptureFailure, refusal};
use checklist_domain::media_intake::MAX_ROWS;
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
    args: &mut Value,
    placeholder: &Value,
) -> Result<Vec<(usize, WorkspaceFile)>, CaptureFailure> {
    let allowed = ["project_id", "round_id", "sources", "mapping"];
    if args
        .as_object()
        .is_none_or(|fields| fields.keys().any(|key| !allowed.contains(&key.as_str())))
    {
        return Err(invalid());
    }
    let rows = args["sources"]
        .as_array_mut()
        .filter(|rows| !rows.is_empty() && rows.len() <= MAX_ROWS)
        .ok_or_else(invalid)?;
    let mut files = Vec::new();
    for (index, row) in rows.iter_mut().enumerate() {
        let fields = row.as_object_mut().ok_or_else(invalid)?;
        if let Some(file) = take_media_file(fields, placeholder)? {
            files.push((index, file));
        }
    }
    Ok(files)
}

fn take_media_file(
    fields: &mut Map<String, Value>,
    placeholder: &Value,
) -> Result<Option<WorkspaceFile>, CaptureFailure> {
    let Some(path) = fields.remove("path") else {
        return Ok(None);
    };
    if fields.keys().any(|key| key != "columns") {
        return Err(invalid());
    }
    let file = workspace_file(path)?;
    fields.insert("object_id".into(), placeholder.clone());
    Ok(Some(file))
}

pub fn take_import_file(args: &mut Value) -> Result<WorkspaceFile, CaptureFailure> {
    let fields = args.as_object_mut().ok_or_else(invalid)?;
    let allowed = [
        "path",
        "project_id",
        "source_format",
        "source_namespace",
        "epic_id",
        "expected_revision",
        "preview_digest",
    ];
    if fields.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid());
    }
    workspace_file(fields.remove("path").ok_or_else(invalid)?)
}

fn workspace_file(path: Value) -> Result<WorkspaceFile, CaptureFailure> {
    let (AssetSource::Workspace(path), name) =
        take_source(&mut Map::from_iter([("path".into(), path)]), false)?
    else {
        return Err(invalid());
    };
    Ok(WorkspaceFile { path, name })
}

fn invalid() -> CaptureFailure {
    refusal("INVALID_INPUT")
}
