use super::super::{
    Mcp, ToolIntent, intent_digest, request_limits::check_asset_forward_size, tool_error,
    unknown_outcome,
};
use super::SourceCapture;
use super::source::{CaptureFailure, receipt_failure, refusal, stage_failure};
use super::source_upload::{complete_upload, transfer_request, upload_command};
use crate::commands::{BrokerBinding, Digest, Error, Session, canonical_id};
use checklist_domain::identity::{capability_allows as allows, identifier_valid};
use reqwest::{StatusCode, header};
use serde_json::{Map, Value, json};
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read, Seek},
    sync::{Arc, Mutex},
};
use tokio::time::Instant;
use uuid::Uuid;

const RECEIPTS: usize = 64;

#[derive(Clone, Copy)]
pub(super) enum Asset {
    Attachment,
    Icon,
}

impl Asset {
    pub(super) fn local_call(request: &Value) -> Option<Self> {
        if request["method"] != "tools/call" {
            return None;
        }
        let params = &request["params"];
        let args = &params["arguments"];
        match params["name"].as_str()? {
            "attachment_add" if args.get("path").is_some() || args.get("source").is_some() => {
                Some(Self::Attachment)
            }
            "project_icon_import" if args.get("path").is_some() => Some(Self::Icon),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Attachment => "attachment_add",
            Self::Icon => "project_icon_import",
        }
    }

    fn max_bytes(self) -> u64 {
        match self {
            Self::Attachment => 500 * 1024 * 1024,
            Self::Icon => 5 * 1024 * 1024,
        }
    }

    pub(super) async fn exchange(
        self,
        mcp: &mut Mcp,
        binding: &BrokerBinding,
        check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
        mut request: Value,
        (deadline, dispatch): (Instant, impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>),
    ) -> Value {
        let id = request["id"].clone();
        if request["jsonrpc"] != "2.0"
            || !(id.is_string() || id.is_i64() || id.is_u64())
            || request["params"]
                .get("_meta")
                .is_some_and(|meta| !meta.is_object())
        {
            return super::rpc_error(id, -32600, "Invalid Request");
        }
        let intent = match ToolIntent::parse(&mut request["params"]) {
            Ok(intent) => intent,
            Err(_) => return reply(id, refusal("INVALID_INPUT")),
        };
        if !binding.roles.contains("worker") || !allows(&binding.capabilities, self.name(), true) {
            return reply(id, refusal("FORBIDDEN"));
        }
        let Some(source) = check.source else {
            return reply(id, refusal("FILE_ACCESS_REQUIRED"));
        };
        let Ok(basis) = intent_digest(self.name(), &intent.logical_args) else {
            return reply(id, refusal("INVALID_INPUT"));
        };
        let stages = mcp.stages.clone();
        let normalized = match staged_args(
            self,
            source,
            &mcp.session,
            (intent, &request),
            &stages,
            (basis, deadline, check),
        )
        .await
        {
            Ok(value) => value,
            Err(CaptureFailure::Upstream(Error::Http(StatusCode::FORBIDDEN))) if check.lost => {
                return reply(id, refusal("FILE_ACCESS_REQUIRED"));
            }
            Err(error) => return reply(id, error),
        };
        if check.verify().await.is_err() {
            return reply(id, refusal("FILE_ACCESS_REQUIRED"));
        }
        request["params"]["arguments"] = normalized.clone();
        let announce = async |command| {
            dispatch(command).await?;
            stages.remember(command, basis, normalized);
            Ok(())
        };
        let response = mcp
            .exchange_with_dispatch(request, Some(deadline), announce, check)
            .await;
        if check.lost
            && response["result"]["structuredContent"]["error"]["code"] == "NOT_AUTHORIZED"
        {
            return reply(id, refusal("FILE_ACCESS_REQUIRED"));
        }
        response
    }
}

#[derive(Clone, Default)]
pub(crate) struct StageReceipts(Arc<Mutex<VecDeque<StageReceipt>>>);

struct StageReceipt {
    command: Uuid,
    basis: Digest,
    args: Value,
}

impl StageReceipts {
    fn remember(&self, command: Option<Uuid>, basis: Digest, mut args: Value) {
        let Some(command) = command else {
            return;
        };
        args.as_object_mut()
            .expect("normalized asset arguments")
            .remove("command_id");
        let mut queue = self.0.lock().expect("local command stage lock");
        if queue.iter().any(|stage| stage.command == command) {
            return;
        }
        if queue.len() == RECEIPTS {
            queue.pop_front();
        }
        queue.push_back(StageReceipt {
            command,
            basis,
            args,
        });
    }

    fn restore(&self, command: Uuid, basis: Digest) -> Result<Value, CaptureFailure> {
        let queue = self.0.lock().expect("local command stage lock");
        let record = queue
            .iter()
            .find(|stage| stage.command == command)
            .ok_or(Error::Unknown(command))?;
        if record.basis != basis {
            return Err(refusal("INVALID_INPUT"));
        }
        Ok(record.args.clone())
    }
}

async fn staged_args(
    asset: Asset,
    source: &Arc<dyn SourceCapture>,
    session: &Session,
    (intent, request): (ToolIntent, &Value),
    stages: &StageReceipts,
    (basis, deadline, check): (
        Digest,
        Instant,
        &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Result<Value, CaptureFailure> {
    let mut args = match intent.prior_id {
        Some(command) => stages.restore(command, basis)?,
        None => {
            let args = LocalInput::new(asset, intent.logical_args)?;
            args.check_forwarded_size(asset, request)?;
            args.upload(asset, source, session, deadline, check).await?
        }
    };
    if let Some(command) = intent.arg_field {
        args["command_id"] = command;
    }
    Ok(args)
}

struct LocalInput {
    path: String,
    project: String,
    task: Option<String>,
    name: String,
    expected: Option<Digest>,
    args: Map<String, Value>,
}

impl LocalInput {
    fn new(asset: Asset, mut args: Map<String, Value>) -> Result<Self, CaptureFailure> {
        let invalid = || refusal("INVALID_INPUT");
        if matches!(asset, Asset::Icon)
            && args
                .keys()
                .any(|key| !matches!(key.as_str(), "path" | "project_id" | "expected_revision"))
        {
            return Err(invalid());
        }
        let path = take_path(asset, &mut args)?;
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
        let name = take_name(&mut args, &path)?;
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
            path,
            project,
            task,
            name,
            expected,
            args,
        })
    }

    async fn upload(
        mut self,
        asset: Asset,
        source: &Arc<dyn SourceCapture>,
        session: &Session,
        deadline: Instant,
        check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> Result<Value, CaptureFailure> {
        check.verify().await?;
        let stage = Arc::clone(source);
        let limit = asset.max_bytes();
        let path = std::mem::take(&mut self.path);
        let (mut file, size, hash) =
            tokio::task::spawn_blocking(move || stage.stage_file(&path, limit, deadline))
                .await
                .map_err(|_| refusal("FILE_ACCESS_REQUIRED"))?
                .map_err(stage_failure)?;
        let digest: Digest =
            serde_json::from_value(json!(hash)).map_err(|_| refusal("SOURCE_CHANGED"))?;
        if size > limit
            || file.metadata().map_err(stage_failure)?.len() != size
            || self.expected.is_some_and(|expected| expected != digest)
        {
            return Err(refusal("SOURCE_CHANGED"));
        }
        if matches!(asset, Asset::Icon) {
            check_icon_header(&mut file)?;
        }
        let (upload, object) = self
            .put(asset, session, (file, size, digest), check)
            .await?;
        if matches!(asset, Asset::Icon) {
            let published =
                complete_upload(session, &self.project, &upload, deadline, check).await?;
            if published["upload_id"] != upload
                || published["object_id"] != object
                || published["object_version"] != 1
                || serde_json::from_value::<Digest>(published["sha256"].clone()).is_err()
                || !published["size"]
                    .as_u64()
                    .is_some_and(|size| (1..=limit).contains(&size))
            {
                return Err(refusal("SOURCE_CHANGED"));
            }
        }
        Ok(staged_arguments(
            self.args, &self.name, asset, digest, &upload,
        ))
    }

    fn check_forwarded_size(&self, asset: Asset, request: &Value) -> Result<(), CaptureFailure> {
        let projected = staged_arguments(
            self.args.clone(),
            &self.name,
            asset,
            Digest::hash(b""),
            &Uuid::nil().to_string(),
        );
        check_asset_forward_size(request, projected).map_err(|_| refusal("INVALID_INPUT"))
    }

    async fn put(
        &self,
        asset: Asset,
        session: &Session,
        (file, size, digest): (File, u64, Digest),
        check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> Result<(String, String), CaptureFailure> {
        let kind = match asset {
            Asset::Attachment => "attachment",
            Asset::Icon => "project_icon",
        };
        let path = ["v1", "projects", &self.project, "uploads"];
        let reserved = upload_command(
            session,
            &path,
            json!({
                "task_id":self.task,"kind":kind,"name":self.name,"size":size,"sha256":digest,
            }),
            check,
        )
        .await?;
        let data = &reserved["data"];
        if reserved["command_outcome"] != "succeeded"
            || data["sha256"] != json!(digest)
            || data["size"] != size
            || data["object_version"] != 1
            || data["state"] != "reserved"
        {
            return Err(receipt_failure(&reserved, "ASSET_UPLOAD_REFUSED"));
        }
        let upload = data["upload_id"]
            .as_str()
            .filter(|id| canonical_id(id).is_ok())
            .ok_or_else(|| refusal("ASSET_UPLOAD_REFUSED"))?;
        let object = data["object_id"]
            .as_str()
            .filter(|id| canonical_id(id).is_ok())
            .ok_or_else(|| refusal("ASSET_UPLOAD_REFUSED"))?;
        let request = transfer_request(session, &data["transfer"], size, digest)?
            .header(header::CONTENT_LENGTH, size)
            .body(tokio::fs::File::from_std(file));
        if !check
            .send(crate::commands::send(request))
            .await?
            .status()
            .is_success()
        {
            return Err(refusal("ASSET_UPLOAD_REFUSED"));
        }
        Ok((upload.into(), object.into()))
    }
}

fn staged_arguments(
    mut args: Map<String, Value>,
    name: &str,
    asset: Asset,
    digest: Digest,
    upload: &str,
) -> Value {
    if matches!(asset, Asset::Attachment) {
        args.insert("name".into(), json!(name));
        args.insert("expected_sha256".into(), json!(digest));
    }
    args.insert("staged_upload".into(), json!(upload));
    Value::Object(args)
}

fn check_icon_header(file: &mut File) -> Result<(), CaptureFailure> {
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

fn take_name(args: &mut Map<String, Value>, path: &str) -> Result<String, CaptureFailure> {
    let name = args
        .remove("name")
        .map(input_string)
        .transpose()?
        .or_else(|| path.rsplit('/').next().map(str::to_owned))
        .ok_or_else(|| refusal("INVALID_INPUT"))?;
    if name.is_empty()
        || name.len() > 255
        || name.contains(['/', '\\', '%'])
        || name.chars().any(char::is_control)
    {
        return Err(refusal("INVALID_INPUT"));
    }
    Ok(name)
}

fn input_string(value: Value) -> Result<String, CaptureFailure> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| refusal("INVALID_INPUT"))
}

fn parse_id(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|id| identifier_valid(id))
}

fn take_path(asset: Asset, args: &mut Map<String, Value>) -> Result<String, CaptureFailure> {
    let path = args.remove("path").map(input_string).transpose()?;
    let source = args.remove("source");
    let path = match (asset, path, source) {
        (_, Some(path), None) => path,
        (Asset::Attachment, None, Some(Value::Object(mut source)))
            if source
                .keys()
                .all(|key| matches!(key.as_str(), "kind" | "path"))
                && source.get("kind").and_then(Value::as_str) == Some("workspace_file") =>
        {
            input_string(
                source
                    .remove("path")
                    .ok_or_else(|| refusal("INVALID_INPUT"))?,
            )?
        }
        _ => return Err(refusal("INVALID_INPUT")),
    };
    if args.remove("mode").is_some_and(|mode| mode != "managed") {
        return Err(refusal("FILE_ACCESS_REQUIRED"));
    }
    if path.is_empty() || path.len() > 4000 || path.chars().any(char::is_control) {
        return Err(refusal("INVALID_INPUT"));
    }
    Ok(path)
}

fn reply(id: Value, failure: CaptureFailure) -> Value {
    match failure {
        CaptureFailure::Refused(code) => {
            let message = match code.as_str() {
                "ICON_DIMENSIONS" => "Choose an image with 1 to 4,096 pixels per edge.",
                "ICON_ANIMATED" => "Choose a still image.",
                "ICON_FORMAT_UNSUPPORTED" => "Choose a PNG, JPEG or WebP image.",
                "ICON_INVALID_IMAGE" => "The image is incomplete or cannot be decoded.",
                _ => &code,
            };
            tool_error(id, &code, message, None)
        }
        CaptureFailure::Upstream(Error::Unknown(command)) => unknown_outcome(id, command),
        CaptureFailure::Upstream(Error::Http(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) => {
            tool_error(id, "NOT_AUTHORIZED", "NOT_AUTHORIZED", None)
        }
        CaptureFailure::Upstream(_) => {
            tool_error(id, "CHECKLIST_UNAVAILABLE", "CHECKLIST_UNAVAILABLE", None)
        }
    }
}

#[cfg(test)]
mod tests;
