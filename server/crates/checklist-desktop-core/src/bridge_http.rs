//! Scoped HTTP read, owner command, owner HTTP write, and binary upload/download request
//! preparers for `DesktopBridge`.

use crate::api_path::decode_base64_bounded;
use crate::bridge::{BridgeDispatch, DesktopBridge};
use crate::bridge_protocol::BridgeRequest;
use crate::error::{DesktopError, DesktopResult};
use crate::transport::{OwnerCommandInput, OwnerHttpWriteInput};
use checklist_wire::browser_write::{LARGE_COMMAND_BODY_LIMIT, browser_upload_put};
use serde_json::Value;
use uuid::Uuid;

impl DesktopBridge {
    pub(crate) fn prepare_read(&self, req: BridgeRequest) -> DesktopResult<BridgeDispatch> {
        let path = req.field("path").to_owned();
        let validator = req.field("validator").to_owned();
        self.scope.allows_read_path(&path)?;
        let request = self.transport.build_read_request(&path, Some(&validator))?;
        Ok(BridgeDispatch::HttpRead {
            number: req.number,
            path,
            validator,
            request,
        })
    }

    pub(crate) fn prepare_command(&self, req: BridgeRequest) -> DesktopResult<BridgeDispatch> {
        let method = req.field("method").to_owned();
        if !self.capabilities.allows_action(&method) {
            return Err(DesktopError::ScopeDenied(
                "command is not enabled on this desktop surface",
            ));
        }
        let project_id =
            (!req.field("project_id").is_empty()).then(|| req.field("project_id").to_owned());
        self.scope
            .allows_owner_command(&method, project_id.as_deref())?;
        let command_id = parse_canonical_uuid(req.field("command_id"))?;
        let args: Value = serde_json::from_str(req.field("body"))
            .map_err(|_| DesktopError::InvalidProtocol("command body must be valid JSON"))?;
        let input = OwnerCommandInput {
            method: &method,
            command_id,
            project_id: project_id.as_deref(),
            args: &args,
            admission_proof: None,
            envelope: None,
        };
        let request = self.transport.build_command_request(&input)?;
        Ok(BridgeDispatch::HttpCommand {
            number: req.number,
            method,
            command_id,
            project_id,
            args,
            request,
        })
    }

    pub(crate) fn prepare_http_write(&self, req: BridgeRequest) -> DesktopResult<BridgeDispatch> {
        if !self.capabilities.allows_action("*") {
            return Err(DesktopError::ScopeDenied(
                "owner HTTP writes require full write capability",
            ));
        }
        let path = req.field("path").to_owned();
        let requested_project =
            (!req.field("project_id").is_empty()).then(|| req.field("project_id").to_owned());
        let (wire_method, project_id) = self
            .scope
            .allows_http_write(&path, requested_project.as_deref())?;
        let command_id = parse_canonical_uuid(req.field("command_id"))?;
        let args: Value = serde_json::from_str(req.field("body"))
            .map_err(|_| DesktopError::InvalidProtocol("httpWrite body must be valid JSON"))?;
        if wire_method == "upload_reissue" {
            validate_reissue(&path, project_id.as_deref(), &args)?;
        }
        let input = OwnerHttpWriteInput {
            path: &path,
            command_id,
            project_id: project_id.as_deref(),
            args: &args,
            admission_proof: None,
            envelope: None,
        };
        let request = self.transport.build_http_write_request(&input)?;
        Ok(BridgeDispatch::HttpWrite {
            number: req.number,
            path,
            command_id,
            project_id,
            args,
            request,
        })
    }

    pub(crate) fn prepare_upload_bytes(&self, req: BridgeRequest) -> DesktopResult<BridgeDispatch> {
        if !self.capabilities.allows_action("*") {
            return Err(DesktopError::ScopeDenied(
                "uploads require write capability",
            ));
        }
        let path = req.field("path");
        let Some((selector, _upload_id)) = browser_upload_put(path) else {
            return Err(DesktopError::ScopeDenied("unsupported scoped upload path"));
        };
        let _ = self.scope.allows_encoded_selector(selector)?;
        let bytes = decode_base64_bounded(req.field("bytes_base64"), LARGE_COMMAND_BODY_LIMIT)?;
        let request = self.transport.build_scoped_upload_request(
            path,
            req.field("upload_token"),
            bytes,
            req.field("content_type"),
        )?;
        Ok(BridgeDispatch::HttpTransfer {
            number: req.number,
            request,
        })
    }

    pub(crate) fn prepare_download_bytes(
        &self,
        req: BridgeRequest,
    ) -> DesktopResult<BridgeDispatch> {
        let path = req.field("path");
        self.scope.allows_read_path(path)?;
        let range = (!req.field("range").is_empty()).then(|| req.field("range"));
        let request = self.transport.build_scoped_download_request(path, range)?;
        Ok(BridgeDispatch::HttpTransfer {
            number: req.number,
            request,
        })
    }
}

fn parse_canonical_uuid(raw: &str) -> DesktopResult<Uuid> {
    let parsed = Uuid::parse_str(raw)
        .map_err(|_| DesktopError::InvalidProtocol("invalid canonical command_id"))?;
    if parsed.is_nil() || parsed.to_string() != raw {
        return Err(DesktopError::InvalidProtocol(
            "invalid canonical command_id",
        ));
    }
    Ok(parsed)
}

fn validate_reissue(path: &str, project_id: Option<&str>, args: &Value) -> DesktopResult<()> {
    parse_canonical_uuid(path.rsplit('/').nth(1).unwrap_or_default())?;
    parse_canonical_uuid(args["reservation_command_id"].as_str().unwrap_or_default())?;
    if project_id.is_none() || args.as_object().is_none_or(|fields| fields.len() != 3) {
        return Err(DesktopError::InvalidProtocol(
            "invalid upload reissue selector",
        ));
    }
    Ok(())
}
