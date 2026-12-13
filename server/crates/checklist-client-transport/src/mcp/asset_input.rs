use super::asset::{AssetSource, attachment_stage_failure, take_source};
use crate::{
    StagedFile,
    command::canonical_id,
    source::{
        SourceCapture,
        failure::{CaptureFailure, receipt_failure, refusal, stage_failure},
    },
};
use checklist_domain::identity::{Digest, identifier_valid};
use reqwest::Body;
use serde_json::{Map, Value, json};
use std::{
    io::{Read, Seek},
    sync::Arc,
};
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
        if request["method"] != "tools/call" {
            return None;
        }
        let params = &request["params"];
        let args = &params["arguments"];
        let name = params["name"].as_str()?;
        match name {
            "attachment_add" if args.get("path").is_some() || args.get("source").is_some() => {
                Some(Self::Attachment)
            }
            "project_icon_import" if args.get("path").is_some() => Some(Self::Icon),
            _ => super::project_asset::local_call(name, args),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Attachment => "attachment_add",
            Self::Icon => "project_icon_import",
            Self::Media => "media_intake_preview",
            Self::ImportPreview => "import_preview",
            Self::ImportCommit => "import_commit",
        }
    }

    pub fn max_bytes(self) -> u64 {
        match self {
            Self::Attachment | Self::Media => 500 * 1024 * 1024,
            Self::Icon => 5 * 1024 * 1024,
            Self::ImportPreview | Self::ImportCommit => {
                checklist_domain::project_transfer::MAX_DOCUMENT as u64
            }
        }
    }

    pub fn upload_kind(self) -> &'static str {
        match self {
            Self::Attachment => "attachment",
            Self::Icon => "project_icon",
            Self::Media => "media",
            Self::ImportPreview | Self::ImportCommit => "project_import",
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
        let invalid = || refusal("INVALID_INPUT");
        if matches!(asset, Asset::Icon)
            && args
                .keys()
                .any(|key| !matches!(key.as_str(), "path" | "project_id" | "expected_revision"))
        {
            return Err(invalid());
        }
        let (selection, name) = take_source(&mut args, matches!(asset, Asset::Attachment))?;
        let project = parse_id(args.get("project_id"))
            .ok_or_else(invalid)?
            .to_owned();
        let task = parse_id(args.get("task_id")).map(str::to_owned);
        if matches!(asset, Asset::Attachment) != task.is_some()
            || args
                .get("expected_revision")
                .is_some_and(|value| value.as_i64().is_none_or(|v| v < 0))
            || args
                .get("description")
                .is_some_and(|value| value.as_str().is_none_or(|v| v.len() > 4000))
        {
            return Err(invalid());
        }
        let expected = args
            .remove("expected_sha256")
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| invalid())?;
        let allowed = ["project_id", "task_id", "description", "expected_revision"];
        if args.keys().any(|key| !allowed.contains(&key.as_str())) {
            return Err(invalid());
        }
        Ok(Self {
            selection,
            project,
            task,
            name,
            expected,
            args,
        })
    }

    pub async fn prepare(
        &mut self,
        asset: Asset,
        source: &Arc<dyn SourceCapture>,
        deadline: Instant,
    ) -> Result<(Body, u64, Digest), CaptureFailure> {
        let result = match &mut self.selection {
            AssetSource::Report(text) => {
                let bytes = std::mem::take(text).into_bytes();
                let digest = Digest::hash(&bytes);
                let size = bytes.len() as u64;
                (Body::from(bytes), size, digest)
            }
            AssetSource::Workspace(path) => {
                prepare_workspace(asset, source, std::mem::take(path), deadline).await?
            }
        };
        if self.expected.is_some_and(|expected| expected != result.2) {
            return Err(refusal("SOURCE_CHANGED"));
        }
        Ok(result)
    }

    pub fn staged_arguments(&self, asset: Asset, digest: Digest, upload: &str) -> Value {
        let mut args = self.args.clone();
        if matches!(asset, Asset::Attachment) {
            args.insert("name".into(), json!(self.name));
            args.insert("expected_sha256".into(), json!(digest));
        }
        args.insert("staged_upload".into(), json!(upload));
        Value::Object(args)
    }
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

pub(super) fn parse_id(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|id| identifier_valid(id))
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

fn icon_header(header: &[u8; 12]) -> bool {
    header.starts_with(b"\x89PNG\r\n\x1a\n")
        || header.starts_with(b"\xff\xd8")
        || (header.starts_with(b"RIFF") && &header[8..] == b"WEBP")
}

pub fn reservation(
    reserved: &Value,
    size: u64,
    digest: Digest,
) -> Result<(&str, &str), CaptureFailure> {
    if let Some(id) = crate::object::unavailable_receipt_id(reserved) {
        return Err(CaptureFailure::ReservationReceiptUnavailable(
            id,
            reserved.clone(),
        ));
    }
    let data = &reserved["data"];
    if reserved["command_outcome"] != "succeeded"
        || data["sha256"] != json!(digest)
        || data["size"] != size
        || data["object_version"] != 1
        || data["state"] != "reserved"
    {
        return Err(receipt_failure(reserved, "ASSET_UPLOAD_REFUSED"));
    }
    let [Some(upload), Some(object)] = ["upload_id", "object_id"]
        .map(|key| data[key].as_str().filter(|id| canonical_id(id).is_ok()))
    else {
        return Err(refusal("ASSET_UPLOAD_REFUSED"));
    };
    Ok((upload, object))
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
