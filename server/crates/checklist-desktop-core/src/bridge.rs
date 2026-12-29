//! Protocol v1 dispatcher connecting `apps/web/desktop-adapter.js`, `DesktopScope`,
//! `DesktopTransport`, and `DesktopHostHooks`.

use crate::bridge_hooks::handle_host_hook;
use crate::bridge_protocol::{
    BridgeCapabilities, BridgeEvent, BridgeOperation, BridgeReply, BridgeRequest, parse_view_cursor,
};
use crate::error::{DesktopError, DesktopResult};
use crate::hooks::DesktopHostHooks;
use crate::scope::DesktopScope;
use crate::transport::{DesktopTransport, OwnerCommandInput};
use reqwest::Request;
use serde_json::{Map, Value};
use std::sync::Arc;
use uuid::Uuid;

pub use crate::bridge_runtime::DesktopRuntime;

/// Outcome of validating one incoming protocol v1 IPC message before async network execution.
#[derive(Debug)]
pub enum BridgeDispatch {
    Reply(BridgeReply),
    HttpRead {
        number: u64,
        path: String,
        validator: String,
        request: Request,
    },
    HttpCommand {
        number: u64,
        method: String,
        command_id: Uuid,
        project_id: Option<String>,
        args: Value,
        request: Request,
    },
    HttpTransfer {
        number: u64,
        request: Request,
    },
}

/// Stateful per-WebView protocol v1 bridge enforcing exact view UUID, scope, and host hooks.
pub struct DesktopBridge {
    pub(crate) view: Uuid,
    pub(crate) last_number: u64,
    pub(crate) opened: bool,
    pub(crate) closed: bool,
    pub(crate) subscribed: bool,
    pub(crate) stream_sequence: u64,
    capabilities: BridgeCapabilities,
    pub(crate) scope: DesktopScope,
    pub(crate) transport: DesktopTransport,
    pub(crate) hooks: Arc<dyn DesktopHostHooks>,
}

impl DesktopBridge {
    pub fn new(
        view: Uuid,
        capabilities: BridgeCapabilities,
        scope: DesktopScope,
        transport: DesktopTransport,
        hooks: Arc<dyn DesktopHostHooks>,
    ) -> DesktopResult<Self> {
        if view.is_nil() {
            return Err(DesktopError::InvalidConfig("desktop view UUID cannot be nil"));
        }
        capabilities.validate()?;
        Ok(Self {
            view,
            last_number: 0,
            opened: false,
            closed: false,
            subscribed: false,
            stream_sequence: 0,
            capabilities,
            scope,
            transport,
            hooks,
        })
    }

    pub fn scope(&self) -> &DesktopScope {
        &self.scope
    }

    pub fn transport(&self) -> &DesktopTransport {
        &self.transport
    }

    /// Parse, validate, and route one protocol v1 IPC message without performing network I/O.
    pub fn prepare_request(&mut self, raw_json: &str) -> DesktopResult<BridgeDispatch> {
        if self.closed {
            return Err(DesktopError::InvalidProtocol("desktop view is closed"));
        }
        let req = BridgeRequest::parse(raw_json, self.view, self.last_number)?;
        self.last_number = req.number;
        if req.operation == BridgeOperation::Failed {
            self.close();
            return Ok(self.empty_ok(req.number));
        }
        if req.operation == BridgeOperation::Open {
            return self.handle_open(req.number);
        }
        if !self.opened {
            return Err(DesktopError::InvalidProtocol(
                "request arrived before protocol open handshake",
            ));
        }
        self.route_opened(req)
    }

    fn handle_open(&mut self, number: u64) -> DesktopResult<BridgeDispatch> {
        if self.opened {
            return Err(DesktopError::InvalidProtocol("duplicate protocol open"));
        }
        self.opened = true;
        let value = serde_json::to_value(&self.capabilities)
            .map_err(|_| DesktopError::InvalidProtocol("capabilities encoding failed"))?;
        let data = value
            .as_object()
            .cloned()
            .ok_or(DesktopError::InvalidProtocol("capabilities must encode as object"))?;
        Ok(BridgeDispatch::Reply(BridgeReply::success(
            self.view, number, data,
        )))
    }

    fn route_opened(&mut self, req: BridgeRequest) -> DesktopResult<BridgeDispatch> {
        match req.operation {
            BridgeOperation::Read => self.prepare_read(req),
            BridgeOperation::Command => self.prepare_command(req),
            BridgeOperation::UploadTransfer => self.prepare_upload(req),
            BridgeOperation::DownloadTransfer => self.prepare_download(req),
            BridgeOperation::Subscribe => self.handle_subscribe(req),
            BridgeOperation::Unsubscribe => self.handle_unsubscribe(req.number),
            BridgeOperation::Forgot => self.handle_forgot(req),
            BridgeOperation::Place => Ok(self.empty_ok(req.number)),
            BridgeOperation::AdminRead
            | BridgeOperation::AdminDraft
            | BridgeOperation::AdminPropose => self.handle_admin(req),
            BridgeOperation::HostPickFiles
            | BridgeOperation::HostReveal
            | BridgeOperation::HostClipboard
            | BridgeOperation::HostNotify
            | BridgeOperation::HostUpdateStatus
            | BridgeOperation::HostUpdateAction
            | BridgeOperation::HostWindowGeometry => handle_host_hook(self, req),
            BridgeOperation::Open | BridgeOperation::Failed => {
                Err(DesktopError::InvalidProtocol("unexpected lifecycle operation"))
            }
        }
    }

    fn prepare_read(&self, req: BridgeRequest) -> DesktopResult<BridgeDispatch> {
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

    fn prepare_command(&self, req: BridgeRequest) -> DesktopResult<BridgeDispatch> {
        let method = req.field("method").to_owned();
        if !self.capabilities.allows_action(&method) {
            return Err(DesktopError::ScopeDenied(
                "command is not enabled on this desktop surface",
            ));
        }
        let project_id =
            (!req.field("project_id").is_empty()).then(|| req.field("project_id").to_owned());
        self.scope.allows_owner_command(&method, project_id.as_deref())?;
        let command_id = parse_canonical_uuid(req.field("command_id"))?;
        let args: Value = serde_json::from_str(req.field("body"))
            .map_err(|_| DesktopError::InvalidProtocol("command body must be valid JSON"))?;
        let input = OwnerCommandInput {
            method: &method,
            command_id,
            project_id: project_id.as_deref(),
            args: &args,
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

    fn prepare_upload(&self, req: BridgeRequest) -> DesktopResult<BridgeDispatch> {
        if self.capabilities.actions.is_empty() {
            return Err(DesktopError::ScopeDenied("uploads require write capability"));
        }
        let request = self.transport.build_upload_request(
            req.field("url"),
            req.field("body").as_bytes().to_vec(),
            req.field("content_type"),
        )?;
        Ok(BridgeDispatch::HttpTransfer {
            number: req.number,
            request,
        })
    }

    fn prepare_download(&self, req: BridgeRequest) -> DesktopResult<BridgeDispatch> {
        let range = (!req.field("range").is_empty()).then(|| req.field("range"));
        let request = self.transport.build_download_request(req.field("url"), range)?;
        Ok(BridgeDispatch::HttpTransfer {
            number: req.number,
            request,
        })
    }

    fn handle_subscribe(&mut self, req: BridgeRequest) -> DesktopResult<BridgeDispatch> {
        if self.subscribed {
            return Err(DesktopError::InvalidProtocol("view is already subscribed"));
        }
        let _ = parse_view_cursor(req.field("after"), self.stream_sequence)?;
        self.subscribed = true;
        Ok(self.empty_ok(req.number))
    }

    fn handle_unsubscribe(&mut self, number: u64) -> DesktopResult<BridgeDispatch> {
        self.subscribed = false;
        Ok(self.empty_ok(number))
    }

    fn handle_forgot(&self, req: BridgeRequest) -> DesktopResult<BridgeDispatch> {
        let _ = parse_view_cursor(req.field("after"), self.stream_sequence)?;
        Ok(self.empty_ok(req.number))
    }

    fn empty_ok(&self, number: u64) -> BridgeDispatch {
        BridgeDispatch::Reply(BridgeReply::success(self.view, number, Map::new()))
    }

    fn handle_admin(&self, req: BridgeRequest) -> DesktopResult<BridgeDispatch> {
        self.scope
            .allows_admin_request(req.field("area"), req.field("schema"))?;
        let mut data = Map::new();
        data.insert("area".to_owned(), Value::String(req.field("area").to_owned()));
        data.insert("schema".to_owned(), Value::String("1".to_owned()));
        data.insert("epoch".to_owned(), Value::String(self.scope.epoch().to_string()));
        Ok(BridgeDispatch::Reply(BridgeReply::success(
            self.view, req.number, data,
        )))
    }

    pub(crate) fn reset_event(&mut self) -> BridgeEvent {
        self.stream_sequence += 1;
        BridgeEvent {
            view: self.view.to_string(),
            event_type: "reset".to_owned(),
            sequence: self.stream_sequence,
            project: None,
            kind: None,
            id: None,
            classes: None,
        }
    }
}

fn parse_canonical_uuid(raw: &str) -> DesktopResult<Uuid> {
    let parsed = Uuid::parse_str(raw)
        .map_err(|_| DesktopError::InvalidProtocol("invalid canonical command_id"))?;
    if parsed.is_nil() || parsed.to_string() != raw {
        return Err(DesktopError::InvalidProtocol("invalid canonical command_id"));
    }
    Ok(parsed)
}
