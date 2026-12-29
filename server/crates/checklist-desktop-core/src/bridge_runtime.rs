//! Runtime trait and async dispatch implementation for `DesktopBridge`.

use crate::bridge::{BridgeDispatch, DesktopBridge};
use crate::bridge_protocol::{BridgeEvent, BridgeReply};
use crate::error::{DesktopError, DesktopResult};
use crate::scope::PageProject;
use crate::transport::{OwnerCommandInput, TransportReply};
use checklist_client_transport::sse::Sse;
use serde_json::{Map, Value};
use std::future::Future;
use std::pin::Pin;
use uuid::Uuid;

/// Platform-generic runtime interface driven by native desktop shells (`apps/desktop`, `CL-1036`).
pub trait DesktopRuntime {
    fn view(&self) -> Uuid;
    fn is_opened(&self) -> bool;
    fn is_closed(&self) -> bool;
    fn dispatch_sync(&mut self, raw_json: &str) -> BridgeReply;
    fn dispatch_async<'a>(
        &'a mut self,
        raw_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = BridgeReply> + 'a>>;
    fn open_events<'a>(
        &'a self,
        last_event_id: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = DesktopResult<Sse>> + 'a>>;
    fn emit_change(
        &mut self,
        project: &str,
        kind: &str,
        id: &str,
        classes: Vec<String>,
    ) -> Option<BridgeEvent>;
    fn emit_heartbeat(&self) -> Option<BridgeEvent>;
    fn replace_projects(&mut self, projects: Vec<PageProject>) -> DesktopResult<Option<BridgeEvent>>;
    fn revoke_project(&mut self, project_id: &str) -> Option<BridgeEvent>;
    fn close(&mut self);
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

    fn dispatch_sync(&mut self, raw_json: &str) -> BridgeReply {
        let fallback_number = self.last_number.saturating_add(1);
        match self.prepare_request(raw_json) {
            Ok(BridgeDispatch::Reply(reply)) => reply,
            Ok(
                BridgeDispatch::HttpRead { number, .. }
                | BridgeDispatch::HttpCommand { number, .. }
                | BridgeDispatch::HttpTransfer { number, .. },
            ) => BridgeReply::failure(
                self.view,
                number,
                &DesktopError::UnsupportedOperation("HTTP dispatch requires async execution"),
            ),
            Err(error) => BridgeReply::failure(self.view, fallback_number, &error),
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

    fn replace_projects(&mut self, projects: Vec<PageProject>) -> DesktopResult<Option<BridgeEvent>> {
        Ok(self.scope.replace_projects(projects)?.then(|| self.reset_event()))
    }

    fn revoke_project(&mut self, project_id: &str) -> Option<BridgeEvent> {
        self.scope.revoke_project(project_id).then(|| self.reset_event())
    }

    fn close(&mut self) {
        self.closed = true;
        self.subscribed = false;
    }
}

async fn execute_async(bridge: &mut DesktopBridge, raw_json: &str) -> BridgeReply {
    let fallback_number = bridge.last_number.saturating_add(1);
    let dispatch = match bridge.prepare_request(raw_json) {
        Ok(dispatch) => dispatch,
        Err(error) => return BridgeReply::failure(bridge.view, fallback_number, &error),
    };
    match dispatch {
        BridgeDispatch::Reply(reply) => reply,
        BridgeDispatch::HttpRead {
            number,
            path,
            validator,
            ..
        } => format_transport_reply(bridge.view, number, bridge.transport.read(&path, Some(&validator)).await),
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
                envelope: None,
            };
            format_transport_reply(bridge.view, number, bridge.transport.execute_command(&input).await)
        }
        BridgeDispatch::HttpTransfer { number, .. } => BridgeReply::failure(
            bridge.view,
            number,
            &DesktopError::UnsupportedOperation("transfer request must be executed by host object lane"),
        ),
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
