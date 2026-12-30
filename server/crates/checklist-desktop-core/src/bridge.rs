//! Protocol v1 dispatcher connecting `apps/web/desktop-adapter.js`, `DesktopScope`,
//! `DesktopTransport`, and `DesktopHostHooks`.

use crate::bridge_hooks::handle_host_hook;
use crate::bridge_protocol::{
    BridgeCapabilities, BridgeEvent, BridgeOperation, BridgeReply, BridgeRequest,
    fallback_request_number, parse_view_cursor,
};
use crate::error::{DesktopError, DesktopResult};
use crate::hooks::DesktopHostHooks;
use crate::scope::DesktopScope;
use crate::transport::DesktopTransport;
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
    HttpWrite {
        number: u64,
        path: String,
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
    pub(crate) capabilities: BridgeCapabilities,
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
            return Err(DesktopError::InvalidConfig(
                "desktop view UUID cannot be nil",
            ));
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

    /// Correlate a malformed message only when the envelope identifies a new request.
    /// Consume its sequence number so it cannot later be replayed as a valid action.
    pub fn reject_invalid(&mut self, raw: &str) -> Option<BridgeReply> {
        #[derive(serde::Deserialize)]
        struct Correlation<'a> {
            version: &'a str,
            view: &'a str,
            number: &'a str,
        }
        let header: Correlation<'_> = serde_json::from_str(raw).ok()?;
        let number = header.number.parse::<u64>().ok()?;
        if header.version != crate::PROTOCOL_VERSION
            || header.view != self.view.to_string()
            || number.to_string() != header.number
            || number <= self.last_number
            || number > crate::MAX_REQUEST_NUMBER
        {
            return None;
        }
        self.last_number = number;
        let error = DesktopError::InvalidProtocol("invalid or oversized desktop request");
        Some(BridgeReply::failure(self.view, number, &error))
    }

    /// Parse and route one IPC message while always preserving the parsed request number on error.
    pub(crate) fn prepare_request_tracked(
        &mut self,
        raw_json: &str,
    ) -> Result<BridgeDispatch, (u64, DesktopError)> {
        let pre_parse_number = fallback_request_number(raw_json, self.view, self.last_number);
        if self.closed {
            return Err((
                pre_parse_number,
                DesktopError::InvalidProtocol("desktop view is closed"),
            ));
        }
        let req = BridgeRequest::parse(raw_json, self.view, self.last_number)
            .map_err(|error| (pre_parse_number, error))?;
        let number = req.number;
        self.last_number = number;
        self.dispatch_parsed(req).map_err(|error| (number, error))
    }

    fn dispatch_parsed(&mut self, req: BridgeRequest) -> DesktopResult<BridgeDispatch> {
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
            .ok_or(DesktopError::InvalidProtocol(
                "capabilities must encode as object",
            ))?;
        Ok(BridgeDispatch::Reply(BridgeReply::success(
            self.view, number, data,
        )))
    }

    fn route_opened(&mut self, req: BridgeRequest) -> DesktopResult<BridgeDispatch> {
        match req.operation {
            BridgeOperation::Read => self.prepare_read(req),
            BridgeOperation::Command => self.prepare_command(req),
            BridgeOperation::HttpWrite => self.prepare_http_write(req),
            BridgeOperation::UploadBytes => self.prepare_upload_bytes(req),
            BridgeOperation::DownloadBytes => self.prepare_download_bytes(req),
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
            BridgeOperation::Open | BridgeOperation::Failed => Err(DesktopError::InvalidProtocol(
                "unexpected lifecycle operation",
            )),
        }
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
        data.insert(
            "area".to_owned(),
            Value::String(req.field("area").to_owned()),
        );
        data.insert("schema".to_owned(), Value::String("1".to_owned()));
        data.insert(
            "epoch".to_owned(),
            Value::String(self.scope.epoch().to_string()),
        );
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
