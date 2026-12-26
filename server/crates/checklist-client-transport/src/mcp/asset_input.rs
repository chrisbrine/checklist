mod external_ref;

pub use external_ref::ExternalRefInput;
#[cfg(unix)]
pub use external_ref::inspect_external_ref_data;
use super::asset::{AssetSource, attachment_stage_failure};
use crate::{
    StagedFile, command::canonical_id,
    source::{SourceCapture, failure::{CaptureFailure, invalid_field, receipt_failure, refusal, stage_failure}},
};
use checklist_domain::{
    evidence_wire::{
        client::{
            SHA256, check_reservation_shape, icon_header_valid as icon_header, staged_asset_arguments,
            validate_common_asset_args,
        },
        take_source_wire, take_workspace_file,
    },
    identity::{Digest, identifier_valid},
};
use reqwest::Body;
use serde_json::{Map, Value, json};
use std::{io::{Read, Seek}, sync::Arc};
use tokio::time::Instant;

#[derive(Clone, Copy)]
pub enum Asset {
    Attachment,
    Icon,
    Media,
    ImportPreview,
    ImportCommit,
}

impl Asset {
    pub fn local_call(request: &Value) -> Option<Self> {
        if request["method"] != "tools/call" { return None; }
        let (params, args) = (&request["params"], &request["params"]["arguments"]);
        let name = params["name"].as_str()?;
        match name {
            "attachment_add" if args.get("path").is_some() || args.get("source").is_some() => Some(Self::Attachment),
            "project_icon_import" if args.get("path").is_some() => Some(Self::Icon),
            _ => super::project_asset::local_call(name, args),
        }
    }
    pub fn allows_sourceless(self, r: &Value) -> bool {
        let a = &r["params"]["arguments"];
        matches!(self, Self::Attachment) && a.get("path").is_none() && a["source"]["kind"].as_str() == Some("report_text")
    }
    pub fn require_source(self, r: &Value, s: Option<&Arc<dyn SourceCapture>>) -> Result<Option<Arc<dyn SourceCapture>>, CaptureFailure> {
        if s.is_some() || self.allows_sourceless(r) { Ok(s.cloned()) } else { Err(refusal("FILE_ACCESS_REQUIRED")) }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Attachment => "attachment_add", Self::Icon => "project_icon_import",
            Self::Media => "media_intake_preview", Self::ImportPreview => "import_preview",
            Self::ImportCommit => "import_commit",
        }
    }
    pub fn max_bytes(self) -> u64 {
        match self {
            Self::Attachment | Self::Media => 500 * 1024 * 1024,
            Self::Icon => 5 * 1024 * 1024,
            Self::ImportPreview | Self::ImportCommit => checklist_domain::project_transfer::MAX_DOCUMENT as u64,
        }
    }
    pub fn upload_kind(self) -> &'static str {
        match self {
            Self::Attachment => "attachment", Self::Icon => "project_icon",
            Self::Media => "media", Self::ImportPreview | Self::ImportCommit => "project_import",
        }
    }
}

pub struct LocalInput {
    selection: AssetSource,
    pub project: String,
    pub task: Option<String>,
    pub name: String,
    expected: Option<Digest>,
    args: Map<String, Value>,
}

impl LocalInput {
    pub fn new(asset: Asset, mut args: Map<String, Value>) -> Result<Self, CaptureFailure> {
        let is_attachment = matches!(asset, Asset::Attachment);
        let (selection, name, expected) = if is_attachment {
            let (selection, name) = take_source_wire(&mut args)?;
            (selection, name, take_digest(&mut args)?)
        } else {
            let (path, name) = take_workspace_file("path", args.remove("path"))?;
            (AssetSource::Workspace(path), name, None)
        };
        let (project, task) = validate_common_asset_args(&args, is_attachment, identifier_valid)?;
        Ok(Self { selection, project, task, name, expected, args })
    }

    /// The claim folder's ticket ID, when `task_id` does not name the same ticket.
    fn other_folder(&self) -> Option<&str> {
        let AssetSource::AttemptEvidence { task_id, .. } = &self.selection else { return None };
        Some(task_id.as_str()).filter(|folder| self.task.as_deref() != Some(folder))
    }

    /// The ticket to read before `prepare`: a key never equals the folder's internal ID.
    pub fn unresolved_ticket(&self) -> Option<&str> {
        self.other_folder().and(self.task.as_deref())
    }

    /// Use the internal ID of the ticket that was read. `prepare` still compares it with the folder.
    pub fn resolve_ticket(&mut self, ticket: &Value) {
        self.task = ticket["id"].as_str().map(str::to_owned);
        self.args.insert("task_id".into(), ticket["id"].clone());
    }

    pub async fn prepare(
        &mut self,
        asset: Asset,
        source: Option<&Arc<dyn SourceCapture>>,
        deadline: Instant,
    ) -> Result<(Body, u64, Digest), CaptureFailure> {
        if let Some(folder) = self.other_folder() {
            let expected = format!("the key or internal ID of the ticket of the evidence folder, {folder},");
            return Err(invalid_field("task_id", &expected));
        }
        let result = match &mut self.selection {
            AssetSource::Report(text) => {
                let bytes = std::mem::take(text).into_bytes();
                let (size, digest) = (bytes.len() as u64, Digest::hash(&bytes));
                (Body::from(bytes), size, digest)
            }
            AssetSource::Workspace(path) => prepare_workspace(asset, source.ok_or_else(|| refusal("FILE_ACCESS_REQUIRED"))?, std::mem::take(path), deadline).await?,
            AssetSource::AttemptEvidence { task_id, attempt_id, path } => prepare_evidence(
                source.ok_or_else(|| refusal("FILE_ACCESS_REQUIRED"))?,
                (std::mem::take(task_id), std::mem::take(attempt_id), std::mem::take(path)),
                asset.max_bytes(),
                deadline,
            ).await?,
        };
        if self.expected.is_some_and(|expected| expected != result.2) {
            return Err(refusal("SOURCE_CHANGED"));
        }
        Ok(result)
    }

    pub fn staged_arguments(&self, asset: Asset, digest: Digest, upload: &str) -> Value {
        staged_asset_arguments(
            &self.args,
            matches!(asset, Asset::Attachment),
            &self.name,
            &digest.to_string(),
            upload,
        )
    }
}

fn take_digest(args: &mut Map<String, Value>) -> Result<Option<Digest>, CaptureFailure> {
    let digest = args.remove("expected_sha256").map(serde_json::from_value).transpose();
    digest.map_err(|_| invalid_field("expected_sha256", SHA256))
}

async fn prepare_evidence(
    source: &Arc<dyn SourceCapture>,
    (task_id, attempt_id, path): (String, String, String),
    limit: u64,
    deadline: Instant,
) -> Result<(Body, u64, Digest), CaptureFailure> {
    let stage = Arc::clone(source);
    let (file, size, hash) = tokio::task::spawn_blocking(move || {
        stage.stage_evidence_file((&task_id, &attempt_id), &path, limit, deadline)
    })
    .await
    .map_err(|_| refusal("FILE_ACCESS_REQUIRED"))?
    .map_err(attachment_stage_failure)?;
    let digest = serde_json::from_value(json!(hash)).map_err(|_| refusal("SOURCE_CHANGED"))?;
    if size > limit || file.metadata().map_err(stage_failure)?.len() != size {
        return Err(refusal("SOURCE_CHANGED"));
    }
    Ok((file.into_body(), size, digest))
}

async fn prepare_workspace(
    asset: Asset,
    source: &Arc<dyn SourceCapture>,
    path: String,
    deadline: Instant,
) -> Result<(Body, u64, Digest), CaptureFailure> {
    let (mut file, size, digest) =
        stage_workspace_file(asset, source, (path, asset.max_bytes()), deadline).await?;
    if matches!(asset, Asset::Icon) {
        check_icon_header(&mut file)?;
    }
    Ok((file.into_body(), size, digest))
}

/// Stage one workspace file. The stager refuses a file larger than `limit`
/// with FILE_TOO_LARGE before it copies any byte.
pub async fn stage_workspace_file(
    asset: Asset,
    source: &Arc<dyn SourceCapture>,
    (path, limit): (String, u64),
    deadline: Instant,
) -> Result<(StagedFile, u64, Digest), CaptureFailure> {
    let stage = Arc::clone(source);
    let (file, size, hash) =
        tokio::task::spawn_blocking(move || stage.stage_file(&path, limit, deadline))
            .await
            .map_err(|_| refusal("FILE_ACCESS_REQUIRED"))?
            .map_err(if matches!(asset, Asset::Attachment) {
                attachment_stage_failure
            } else {
                stage_failure
            })?;
    let digest = serde_json::from_value(json!(hash)).map_err(|_| refusal("SOURCE_CHANGED"))?;
    if size > limit || file.metadata().map_err(stage_failure)?.len() != size {
        return Err(refusal("SOURCE_CHANGED"));
    }
    Ok((file, size, digest))
}

fn check_icon_header(file: &mut StagedFile) -> Result<(), CaptureFailure> {
    let mut header = [0; 12];
    file.read_exact(&mut header)
        .map_err(|_| refusal("ICON_INVALID_IMAGE"))?;
    if !icon_header(&header) {
        return Err(refusal("ICON_FORMAT_UNSUPPORTED"));
    }
    file.rewind().map_err(stage_failure)
}

pub fn reservation(reserved: &Value, size: u64, digest: Digest) -> Result<(&str, &str), CaptureFailure> {
    if let Some(id) = crate::object::unavailable_receipt_id(reserved) {
        return Err(CaptureFailure::ReservationReceiptUnavailable(id, reserved.clone()));
    }
    check_reservation_shape(reserved, size, &digest.to_string(), |id| canonical_id(id).is_ok())
        .map_err(|typed| if typed { receipt_failure(reserved, "ASSET_UPLOAD_REFUSED") } else { refusal("ASSET_UPLOAD_REFUSED") })
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;
    #[test]
    fn local_icon_header_accepts_png_jpeg_webp_and_refuses_other_content() {
        for header in [
            b"\x89PNG\r\n\x1a\n1234",
            b"\xff\xd8JPEGbytes!",
            b"RIFF1234WEBP",
        ] {
            assert!(icon_header(header));
        }
        for header in [b"RIFF1234WAVE", b"<svg>payload", b"GIF89asample"] {
            assert!(!icon_header(header));
        }
    }

    #[test]
    fn both_brokers_route_each_local_selector_through_the_same_asset_parser() {
        for (name, arguments, expected_path, limit) in [
            (
                "attachment_add",
                json!({"project_id":"project","task_id":"ticket","path":"notes.txt"}),
                "notes.txt",
                500 * 1024 * 1024,
            ),
            (
                "attachment_add",
                json!({"project_id":"project","task_id":"ticket","source":{"kind":"workspace_file","path":"report.txt"}}),
                "report.txt",
                500 * 1024 * 1024,
            ),
            (
                "project_icon_import",
                json!({"project_id":"project","path":"image.webp"}),
                "image.webp",
                5 * 1024 * 1024,
            ),
        ] {
            let request =
                json!({"method":"tools/call","params":{"name":name,"arguments":arguments}});
            let asset = Asset::local_call(&request).unwrap();
            assert_eq!(asset.max_bytes(), limit);
            let parsed = LocalInput::new(asset, arguments.as_object().unwrap().clone())
                .ok()
                .unwrap();
            assert_eq!(
                parsed.selection,
                AssetSource::Workspace(expected_path.into())
            );
        }
        for name in ["attachment_add", "project_icon_import"] {
            let staged = json!({"method":"tools/call","params":{"name":name,"arguments":{"staged_upload":Uuid::new_v4()}}});
            assert!(Asset::local_call(&staged).is_none());
        }
    }
}
