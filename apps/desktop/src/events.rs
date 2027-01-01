use crate::ipc::Signal;
use crate::window::Proxy;
use checklist_client_transport::sse::Frame;
use checklist_desktop_core::{BridgeEvent, DesktopBridge, DesktopRuntime, DesktopTransport};
use serde_json::Value;
use std::time::Duration;

const STREAM_TIMEOUT: Duration = Duration::from_secs(45);

pub async fn listen(
    shared: crate::runtime::Shared,
    mut subscription: tokio::sync::watch::Receiver<bool>,
    mut cursor: Option<String>,
    proxy: Proxy,
) {
    let mut current = shared.current.subscribe();
    let mut link = shared.link.subscribe();
    loop {
        if subscription.wait_for(|enabled| *enabled).await.is_err() {
            return;
        }
        tokio::select! {
            changed=subscription.changed()=>{if changed.is_err(){return;} continue;}
            online=crate::runtime::recovery::online(&mut link)=>if !online{return},
        }
        let transport = current.borrow_and_update().clone();
        let mut received = false;
        tokio::select! {
            changed=subscription.changed()=>if changed.is_err(){return},
            _=link.changed()=>continue,
            _=current.changed()=>continue,
            result=follow(transport,&mut cursor,|f|{received=true; proxy.send_event(Signal::Frame(f)).is_ok()})=>{
                match result{
                    Outcome::Revoked=>{
                        let _=proxy.send_event(Signal::Scope(Vec::new()));
                        shared.interrupt(crate::recovery::Issue::Access);
                        continue;
                    }
                    Outcome::Retry if received=>{
                        tokio::select!{
                            _=tokio::time::sleep(Duration::from_secs(2))=>{},
                            _=link.changed()=>{},
                            _=current.changed()=>{},
                            _=subscription.changed()=>{},
                        }
                    }
                    Outcome::Retry=>shared.interrupt(crate::recovery::Issue::Offline),
                    Outcome::Reset=>{},
                }
            }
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
    let connect = transport.connect_events(cursor.as_deref());
    let Ok(result) = tokio::time::timeout(STREAM_TIMEOUT, connect).await else {
        return Outcome::Retry;
    };
    let mut sse = match result {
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
    while let Ok(Ok(Some(frame))) = tokio::time::timeout(STREAM_TIMEOUT, sse.next()).await {
        if frame.event == "reset" {
            *cursor = None;
            send(frame);
            return Outcome::Reset;
        }
        let id = frame.id.clone();
        if !send(frame) {
            break;
        }
        if id.is_some() {
            *cursor = id;
        }
    }
    Outcome::Retry
}

pub fn project(bridge: &mut DesktopBridge, frame: Frame) -> Option<BridgeEvent> {
    match frame.event.as_str() {
        "heartbeat" | "checkpoint" => bridge.emit_heartbeat(),
        "ready" | "reset" => {
            let mut event = bridge.emit_heartbeat()?;
            event.event_type = frame.event;
            Some(event)
        }
        "change" => change(bridge, serde_json::from_str(&frame.data).ok()?),
        _ => None,
    }
}

/// Extract `(project_id, round_id_or_wildcard)` when a live SSE change concerns
/// media so sibling windows recheck pending receipts and invalidate stale dwells.
pub fn media_change_project(frame: &Frame) -> Option<(String, String)> {
    if frame.event != "change" {
        return None;
    }
    let (v, project, kind, id) = parse_change_fields(serde_json::from_str(&frame.data).ok()?)?;
    if !classes(&v, &kind).iter().any(|c| c == "media") {
        return None;
    }
    let round_id = v["round_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| (kind == "media_round").then_some(id))
        .unwrap_or_else(|| "*".into());
    Some((project, round_id))
}

fn change(bridge: &mut DesktopBridge, v: Value) -> Option<BridgeEvent> {
    let (v, project, kind, id) = parse_change_fields(v)?;
    bridge.emit_change(&project, &kind, &id, classes(&v, &kind))
}

fn parse_change_fields(v: Value) -> Option<(Value, String, String, String)> {
    crate::runtime::check_public(&v).ok()?;
    let project = v["project_id"].as_str()?.to_owned();
    let kind = v["entity_kind"]
        .as_str()
        .or(v["kind"].as_str())
        .unwrap_or("unknown")
        .to_owned();
    let id = v["entity_id"]
        .as_str()
        .or(v["id"].as_str())
        .unwrap_or("*")
        .to_owned();
    Some((v, project, kind, id))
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
