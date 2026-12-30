use crate::ipc::Signal;
use checklist_client_transport::sse::Frame;
use checklist_desktop_core::{BridgeEvent, DesktopBridge, DesktopRuntime, DesktopTransport};
use serde_json::Value;
use std::time::Duration;
use tao::event_loop::EventLoopProxy;

pub async fn listen(
    mut current: tokio::sync::watch::Receiver<DesktopTransport>,
    mut subscription: tokio::sync::watch::Receiver<bool>,
    mut cursor: Option<String>,
    proxy: EventLoopProxy<Signal>,
) {
    loop {
        if subscription.wait_for(|enabled| *enabled).await.is_err() {
            return;
        }
        let transport = current.borrow_and_update().clone();
        tokio::select! {
            changed=subscription.changed()=>if changed.is_err(){return},
            changed=current.changed()=>if changed.is_err(){return},
            result=follow(transport,&mut cursor,|f|proxy.send_event(Signal::Frame(f)).is_ok())=>{
                if result == Outcome::Revoked {
                    let _ = proxy.send_event(Signal::Scope(Vec::new()));
                    return;
                }
                if result == Outcome::Retry {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            },
        }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Outcome {
    Retry,
    Reset,
    Revoked,
}

pub(crate) async fn follow(
    transport: DesktopTransport,
    cursor: &mut Option<String>,
    mut send: impl FnMut(Frame) -> bool,
) -> Outcome {
    use checklist_client_transport::Error::Http;
    use checklist_desktop_core::DesktopError::Transport;
    use reqwest::StatusCode;
    let mut sse = match transport.connect_events(cursor.as_deref()).await {
        Ok(stream) => stream,
        Err(Transport(Http(StatusCode::CONFLICT))) if cursor.is_some() => {
            *cursor = None;
            let mut reset = Frame::default();
            reset.event = "reset".into();
            send(reset);
            return Outcome::Reset;
        }
        Err(Transport(Http(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN))) => {
            *cursor = None;
            return Outcome::Revoked;
        }
        Err(_) => return Outcome::Retry,
    };
    while let Ok(Some(frame)) = sse.next().await {
        if frame.event == "reset" {
            *cursor = None;
            send(frame);
            return Outcome::Reset;
        }
        if let Some(id) = &frame.id {
            *cursor = Some(id.clone());
        }
        if !send(frame) {
            break;
        }
    }
    Outcome::Retry
}

pub fn project(bridge: &mut DesktopBridge, frame: Frame) -> Option<BridgeEvent> {
    match frame.event.as_str() {
        "ready" | "heartbeat" | "checkpoint" => bridge.emit_heartbeat(),
        "reset" => {
            let mut event = bridge.emit_heartbeat()?;
            event.event_type = "reset".into();
            Some(event)
        }
        "change" => change(bridge, serde_json::from_str(&frame.data).ok()?),
        _ => None,
    }
}

fn change(bridge: &mut DesktopBridge, v: Value) -> Option<BridgeEvent> {
    crate::runtime::check_public(&v).ok()?;
    let project = v["project_id"].as_str()?;
    let kind = v["entity_kind"]
        .as_str()
        .or(v["kind"].as_str())
        .unwrap_or("unknown");
    let id = v["entity_id"].as_str().or(v["id"].as_str()).unwrap_or("*");
    bridge.emit_change(project, kind, id, classes(&v, kind))
}

fn classes(event: &Value, entity: &str) -> Vec<String> {
    let projected = event["projections"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let names = if !projected.is_empty() {
        projected
    } else if let Some(name) = event["projection"].as_str() {
        vec![name]
    } else {
        native_classes(entity, event["kind"].as_str().unwrap_or_default())
            .split_whitespace()
            .collect()
    };
    names.into_iter().map(str::to_owned).collect()
}

// A native owner stream has no browser projection hints. Invalidate dependent
// views conservatively when the relational context of an event is unavailable.
fn native_classes(entity: &str, action: &str) -> &'static str {
    if action.starts_with("human_request_") {
        return "needs_you tickets history";
    }
    match entity {
        "request" | "human_request" => "needs_you tickets history",
        "task" | "ticket" => "tickets triages epics needs_you agents received history",
        "project" | "project_settings" => "projects policy tickets agents history",
        "policy" => "policy tickets history",
        "status" | "tag" | "taxonomy" => "taxonomy tickets triages history",
        "triage" | "group" => "triages tickets epics agents history",
        "epic" => "epics tickets integration history",
        "integration" => "integration tickets history",
        _ => activity_classes(entity),
    }
}

fn activity_classes(entity: &str) -> &'static str {
    match entity {
        "message" | "delivery" => "received agents history needs_you tickets",
        "session" | "machine" => "agents received projects tickets history",
        "attachment" | "object" => "media tickets history needs_you",
        "review" | "review_request" | "manifest" | "finding" => "tickets needs_you history",
        "attempt" | "batch" | "relation" => "tickets agents triages history",
        name if name.starts_with("media_") => "media needs_you tickets history",
        _ => {
            "projects tickets triages epics policy taxonomy needs_you agents received history media integration"
        }
    }
}
