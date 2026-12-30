//! Runtime trait and async dispatch implementation for `DesktopBridge`.

use crate::bridge::{BridgeDispatch, DesktopBridge};
use crate::bridge_protocol::{BridgeEvent, BridgeReply};
use crate::error::{DesktopError, DesktopResult};
use crate::scope::PageProject;
use crate::transport::{OwnerCommandInput, OwnerHttpWriteInput, TransportReply};
use checklist_client_transport::sse::Sse;
use reqwest::Request;
use serde_json::{Map, Value};
use std::future::Future;
use std::pin::Pin;
use uuid::Uuid;

/// Platform-generic runtime interface driven by native desktop shells (`apps/desktop`, `CL-1036`).
pub trait DesktopRuntime {
    fn view(&self) -> Uuid;
    fn is_opened(&self) -> bool;
    fn is_closed(&self) -> bool;
    fn prepare_request(&mut self, raw_json: &str) -> DesktopResult<BridgeDispatch>;
    fn dispatch_sync(&mut self, raw_json: &str) -> BridgeReply;
    fn dispatch_async<'a>(
        &'a mut self,
        raw_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = BridgeReply> + 'a>>;
    fn open_events<'a>(
        &'a self,
        last_event_id: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = DesktopResult<Sse>> + 'a>>;
    fn set_transfer_origins(&mut self, origins: Vec<String>) -> DesktopResult<()>;
    fn prepare_signed_upload(
        &self,
        signed_url: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> DesktopResult<Request>;
    fn prepare_signed_download(
        &self,
        signed_url: &str,
        range: Option<&str>,
    ) -> DesktopResult<Request>;
    fn emit_change(
        &mut self,
        project: &str,
        kind: &str,
        id: &str,
        classes: Vec<String>,
    ) -> Option<BridgeEvent>;
    fn emit_heartbeat(&self) -> Option<BridgeEvent>;
    fn replace_projects(
        &mut self,
        projects: Vec<PageProject>,
    ) -> DesktopResult<Option<BridgeEvent>>;
    fn revoke_project(&mut self, project_id: &str) -> Option<BridgeEvent>;
    fn close(&mut self);
}

impl DesktopBridge {
    /// Consume a malformed request's valid correlation so it cannot be replayed.
    pub fn reject_invalid(&mut self, raw: &str) -> Option<BridgeReply> {
        #[derive(serde::Deserialize)]
        struct Correlation<'a> {
            version: &'a str,
            view: &'a str,
            number: &'a str,
        }
        let header: Correlation<'_> = serde_json::from_str(raw).ok()?;
        let number: u64 = header.number.parse().ok()?;
        let valid =
            header.version == crate::PROTOCOL_VERSION && header.view == self.view.to_string();
        if !valid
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
}

impl DesktopRuntime for DesktopBridge {
    fn view(&self) -> Uuid {
        self.view
    }

    fn is_opened(&self) -> bool {
        self.opened
    }

    fn is_closed(&self) -> bool {
        self.closed
    }

    fn prepare_request(&mut self, raw_json: &str) -> DesktopResult<BridgeDispatch> {
        self.prepare_request_tracked(raw_json)
            .map_err(|(_, error)| error)
    }

    fn dispatch_sync(&mut self, raw_json: &str) -> BridgeReply {
        match self.prepare_request_tracked(raw_json) {
            Ok(BridgeDispatch::Reply(reply)) => reply,
            Ok(
                BridgeDispatch::HttpRead { number, .. }
                | BridgeDispatch::HttpCommand { number, .. }
                | BridgeDispatch::HttpWrite { number, .. }
                | BridgeDispatch::HttpTransfer { number, .. },
            ) => BridgeReply::failure(
                self.view,
                number,
                &DesktopError::UnsupportedOperation("HTTP dispatch requires async execution"),
            ),
            Err((number, error)) => BridgeReply::failure(self.view, number, &error),
        }
    }

    fn dispatch_async<'a>(
        &'a mut self,
        raw_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = BridgeReply> + 'a>> {
        Box::pin(async move { execute_async(self, raw_json).await })
    }

    fn open_events<'a>(
        &'a self,
        last_event_id: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = DesktopResult<Sse>> + 'a>> {
        Box::pin(async move { self.transport.connect_events(last_event_id).await })
    }

    fn set_transfer_origins(&mut self, origins: Vec<String>) -> DesktopResult<()> {
        self.transport.set_transfer_origins(origins)
    }

    fn prepare_signed_upload(
        &self,
        signed_url: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> DesktopResult<Request> {
        self.transport
            .build_upload_request(signed_url, bytes, content_type)
    }

    fn prepare_signed_download(
        &self,
        signed_url: &str,
        range: Option<&str>,
    ) -> DesktopResult<Request> {
        self.transport.build_download_request(signed_url, range)
    }

    fn emit_change(
        &mut self,
        project: &str,
        kind: &str,
        id: &str,
        classes: Vec<String>,
    ) -> Option<BridgeEvent> {
        if self.closed
            || !self.subscribed
            || classes.is_empty()
            || !self.scope.allows_project(Some(project))
        {
            return None;
        }
        self.stream_sequence += 1;
        Some(BridgeEvent {
            view: self.view.to_string(),
            event_type: "change".to_owned(),
            sequence: self.stream_sequence,
            project: Some(project.to_owned()),
            kind: Some(kind.to_owned()),
            id: Some(id.to_owned()),
            classes: Some(classes),
        })
    }

    fn emit_heartbeat(&self) -> Option<BridgeEvent> {
        if self.closed || !self.subscribed {
            return None;
        }
        Some(BridgeEvent {
            view: self.view.to_string(),
            event_type: "heartbeat".to_owned(),
            sequence: self.stream_sequence,
            project: None,
            kind: None,
            id: None,
            classes: None,
        })
    }

    fn replace_projects(
        &mut self,
        projects: Vec<PageProject>,
    ) -> DesktopResult<Option<BridgeEvent>> {
        let changed = self.scope.replace_projects(projects)?;
        Ok(changed.then(|| self.reset_event()))
    }

    fn revoke_project(&mut self, project_id: &str) -> Option<BridgeEvent> {
        self.scope
            .revoke_project(project_id)
            .then(|| self.reset_event())
    }

    fn close(&mut self) {
        self.closed = true;
        self.subscribed = false;
    }
}

async fn execute_async(bridge: &mut DesktopBridge, raw_json: &str) -> BridgeReply {
    match bridge.prepare_request_tracked(raw_json) {
        Ok(dispatch) => execute_dispatch(bridge, dispatch).await,
        Err((number, error)) => BridgeReply::failure(bridge.view, number, &error),
    }
}

async fn execute_dispatch(bridge: &DesktopBridge, dispatch: BridgeDispatch) -> BridgeReply {
    match dispatch {
        BridgeDispatch::Reply(reply) => reply,
        BridgeDispatch::HttpRead {
            number,
            path,
            validator,
            ..
        } => {
            let out = bridge.transport.read(&path, Some(&validator)).await;
            format_transport_reply(bridge.view, number, out)
        }
        BridgeDispatch::HttpCommand {
            number,
            method,
            command_id,
            project_id,
            args,
            ..
        } => {
            let input = OwnerCommandInput {
                method: &method,
                command_id,
                project_id: project_id.as_deref(),
                args: &args,
                admission_proof: None,
                envelope: None,
            };
            let out = bridge.transport.execute_command(&input).await;
            format_transport_reply(bridge.view, number, out)
        }
        BridgeDispatch::HttpWrite {
            number,
            path,
            command_id,
            project_id,
            args,
            ..
        } => {
            let input = OwnerHttpWriteInput {
                path: &path,
                command_id,
                project_id: project_id.as_deref(),
                args: &args,
                admission_proof: None,
                envelope: None,
            };
            let out = bridge.transport.execute_http_write(&input).await;
            format_transport_reply(bridge.view, number, out)
        }
        BridgeDispatch::HttpTransfer { number, .. } => {
            let reason = "transfer request must be executed by host object lane";
            let error = DesktopError::UnsupportedOperation(reason);
            BridgeReply::failure(bridge.view, number, &error)
        }
    }
}

fn format_transport_reply(
    view: Uuid,
    number: u64,
    outcome: DesktopResult<TransportReply>,
) -> BridgeReply {
    let reply = match outcome {
        Ok(reply) => reply,
        Err(error) => return BridgeReply::failure(view, number, &error),
    };
    let mut data = Map::new();
    data.insert("status".to_owned(), Value::from(reply.status));
    data.insert("type".to_owned(), Value::String(reply.content_type));
    if let Some(etag) = reply.etag {
        data.insert("etag".to_owned(), Value::String(etag));
    }
    if let Some(body) = reply.body {
        data.insert("body".to_owned(), Value::String(body));
    }
    BridgeReply::success(view, number, data)
}
