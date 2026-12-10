//! The container broker: one channel can carry calls from several conversations.
//!
//! Each `tools/call` names its conversation (the Claude session or the Codex thread
//! that the host finds for the call). The broker enrolls each conversation once, at
//! its first call, and keeps its session for later calls. Before the first enrollment
//! the catalog offers `service_info` and the host's stored catalog of the workspace,
//! because Codex lists the tools only once, when its session starts. The host rechecks
//! the channel before each dispatch; a failed check closes the channel.

use crate::Refusal;
use checklist_client::commands::mcp::{
    channel::{
        BeforeDispatch, BrokerIo, BrokerReply, CONVERSATION_PROOF_TOOL, Disposition,
        broker_deadline, cancel_request, read_value,
    },
    rpc_error, tool_error, tool_error_details,
};
use serde_json::{Value, json};
use std::{collections::{BTreeMap, BTreeSet}, io, ops::ControlFlow};
use tokio::{
    io::{AsyncBufRead, AsyncWrite},
    time::Instant,
};
use uuid::Uuid;

/// The most conversation enrollments one channel holds at once.
const CONVERSATION_LIMIT: usize = 16;

pub(crate) type Enrollment<S> = BeforeDispatch<Result<(S, Vec<Value>), Box<dyn std::fmt::Display>>>;

/// The host side of one admitted channel.
pub(crate) trait Host {
    /// One enrolled conversation.
    type Session;

    /// The conversation that this `tools/call` belongs to.
    fn conversation(&self, request: &Value) -> Result<Uuid, Refusal>;

    /// The shim, the provider and the pipe holders are unchanged.
    fn recheck(&self) -> Result<(), Refusal>;

    fn discovery_current(&self) -> bool {
        true
    }

    /// The tools that the last enrollment in this workspace read; empty before any.
    fn stored_catalog(&self) -> Vec<Value>;

    fn git_capture_available(&self) -> bool;

    /// True when this channel only admits read-only tool calls.
    fn read_only(&self) -> bool {
        false
    }

    /// Native conversations whose rollouts are still held on a shared channel.
    fn held_conversations(&self, deadline: Instant) -> Option<BTreeSet<Uuid>>;
    fn can_release_checkout(&self, session: &mut Self::Session) -> bool;

    /// Enroll the conversation and read its tool catalog.
    async fn enroll(
        &mut self,
        conversation: Uuid,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        window: (&Value, Instant),
    ) -> io::Result<Enrollment<Self::Session>>;

    /// Send one call on an enrolled session. `None` ends the channel.
    async fn exchange(
        &mut self,
        session: &mut Self::Session,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        request: Value,
        deadline: Instant,
    ) -> io::Result<Option<BrokerReply>>;

    /// Mark an enrolled session as revoked so it is not reused on later channels.
    fn revoke(&mut self, _session: &mut Self::Session) {}
}

struct Enrolled<S> {
    session: S,
    schemas: Vec<Value>,
}

/// Serve the broker end of a channel until the front end closes it.
pub(crate) async fn serve<H: Host>(
    host: &mut H,
    origin: &str,
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
) -> io::Result<()> {
    if read_value(reader).await? != json!({"origin":origin}) {
        return Err(io::Error::other(
            "Checklist container channel origin mismatch",
        ));
    }
    let mut io = BrokerIo::new(reader, writer);
    io.reply(&json!({"ready":true})).await?;
    let mut enrolled = BTreeMap::new();
    while let Some(request) = io.next_request().await? {
        if request == cancel_request(&request["cancel_request_id"]) {
            continue;
        }
        let Some((reply, disposition)) = call(host, &mut io, &mut enrolled, request).await? else {
            return Ok(());
        };
        io.reply(&reply).await?;
        if disposition == Disposition::Closing {
            return Ok(());
        }
    }
    Ok(())
}

async fn call<H: Host>(
    host: &mut H,
    io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
    enrolled: &mut BTreeMap<Uuid, Enrolled<H::Session>>,
    request: Value,
) -> io::Result<Option<BrokerReply>> {
    let id = request["id"].clone();
    let respond = |reply| Ok(Some((reply, Disposition::Continue)));
    if request["jsonrpc"] != "2.0" || !(id.is_string() || id.is_i64() || id.is_u64()) {
        return respond(rpc_error(id, -32600, "Invalid Request"));
    }
    let Some(deadline) = broker_deadline(&request) else {
        return respond(deadline_expired(id));
    };
    match request["method"].as_str() {
        Some("tools/list") => return respond(list(host, id, enrolled)),
        Some("tools/call") => {}
        _ => return respond(rpc_error(id, -32601, "Method not found")),
    }
    if let Err(refusal) = host.recheck() {
        let reply = reject(
            id,
            refusal.code(),
            "Checklist closed this container channel.",
        );
        return Ok(Some((reply, Disposition::Closing)));
    }
    let conversation = match host.conversation(&request) {
        Ok(conversation) => conversation,
        Err(refusal) => return respond(unidentified(id, refusal)),
    };
    if !enrolled.contains_key(&conversation) {
        if let Some(status) = capacity_failure(host, enrolled, deadline) {
            let reason = format!("channel_capacity: {} enrolled ({status})", enrolled.len());
            return respond(enrollment_refusal(id, reason));
        }
        let outcome = host.enroll(conversation, io, (&id, deadline)).await?;
        if let ControlFlow::Break(reply) = retain_enrollment(enrolled, conversation, outcome, &id) {
            return Ok(reply);
        }
    }
    execute_enrolled(host, io, enrolled, conversation, request, deadline).await
}

fn capacity_failure<H: Host>(
    host: &H,
    enrolled: &mut BTreeMap<Uuid, Enrolled<H::Session>>,
    deadline: Instant,
) -> Option<&'static str> {
    if enrolled.len() < CONVERSATION_LIMIT {
        return None;
    }
    let Some(held) = host.held_conversations(deadline) else {
        return Some("rollout inventory unavailable");
    };
    // Normal drop saves the enrollment for authenticated resume.
    enrolled.retain(|thread, entry| {
        held.contains(thread) || !host.can_release_checkout(&mut entry.session)
    });
    (enrolled.len() >= CONVERSATION_LIMIT).then_some("held rollouts or local replay state")
}

async fn execute_enrolled<H: Host>(
    host: &mut H,
    io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
    enrolled: &mut BTreeMap<Uuid, Enrolled<H::Session>>,
    conversation: Uuid,
    request: Value,
    deadline: Instant,
) -> io::Result<Option<BrokerReply>> {
    let id = request["id"].clone();
    let Some(entry) = enrolled.get_mut(&conversation) else {
        return Err(io::Error::other(
            "Checklist broker lost its enrollment before dispatch",
        ));
    };
    if let Some(reply) = read_only_refusal(host.read_only(), &id, &request, &entry.schemas) {
        return Ok(Some((reply, Disposition::Continue)));
    }
    let reply = host.exchange(&mut entry.session, io, request, deadline).await?;
    if reply.as_ref().is_some_and(|(_, disposition)| *disposition == Disposition::Revoked) {
        host.revoke(&mut entry.session);
        enrolled.remove(&conversation);
    }
    Ok(reply)
}

fn read_only_refusal(read_only: bool, id: &Value, request: &Value, schemas: &[Value]) -> Option<Value> {
    (read_only && !is_allowed_read_only_call(request, schemas)).then(|| {
        reject(id.clone(), "READ_ONLY_CLI_CHANNEL", "This container CLI channel is read-only. Run mutating tools from an active agent MCP session.")
    })
}

fn retain_enrollment<S>(
    enrolled: &mut BTreeMap<Uuid, Enrolled<S>>,
    conversation: Uuid,
    outcome: Enrollment<S>,
    id: &Value,
) -> ControlFlow<Option<BrokerReply>> {
    let reply = match outcome {
        BeforeDispatch::Finished(Ok((session, schemas))) => {
            enrolled.insert(conversation, Enrolled { session, schemas });
            return ControlFlow::Continue(());
        }
        BeforeDispatch::Finished(Err(reason)) => enrollment_refusal(id.clone(), reason),
        BeforeDispatch::Closed => return ControlFlow::Break(None),
        BeforeDispatch::Cancelled => rpc_error(id.clone(), -32800, "Checklist request cancelled."),
        BeforeDispatch::Expired => deadline_expired(id.clone()),
    };
    ControlFlow::Break(Some((reply, Disposition::Continue)))
}

fn deadline_expired(id: Value) -> Value {
    reject(id, "CHECKLIST_UNAVAILABLE", "Checklist request expired.")
}

fn enrollment_refusal(id: Value, reason: impl std::fmt::Display) -> Value {
    let diagnostic_id = Uuid::new_v4();
    eprintln!(
        "checklist-container-host: enrollment failed diagnostic_id={diagnostic_id} reason={reason}"
    );
    tool_error_details(
        id,
        "CHECKLIST_UNAVAILABLE",
        "Checklist could not enroll this conversation.",
        json!({"diagnostic_id":diagnostic_id}),
        None,
    )
}

/// The enrolled conversations' tools, or the host's stored catalog before the first enrollment.
fn list<H: Host>(host: &H, id: Value, enrolled: &BTreeMap<Uuid, Enrolled<H::Session>>) -> Value {
    if !host.discovery_current() {
        return catalog(id, std::iter::empty(), false, host.read_only());
    }
    let stored = if enrolled.is_empty() {
        host.stored_catalog()
    } else {
        Vec::new()
    };
    let schemas = enrolled.values().map(|entry| &entry.schemas);
    catalog(
        id,
        schemas.chain([&stored]),
        host.git_capture_available(),
        host.read_only(),
    )
}

/// `service_info` and each tool of `schemas`, each name once.
fn catalog<'a>(
    id: Value,
    schemas: impl Iterator<Item = &'a Vec<Value>>,
    git: bool,
    read_only: bool,
) -> Value {
    let mut tools = BTreeMap::new();
    for tool in schemas.flatten() {
        if let Some(name) = tool["name"].as_str()
            && !matches!(name, "service_info" | CONVERSATION_PROOF_TOOL)
            && (git || name != "work_source_capture")
            && (!read_only || is_read_only_tool(tool))
        {
            tools.entry(name).or_insert(tool);
        }
    }
    let mut list = vec![json!({
        "name":"service_info",
        "description":"Read Checklist status for this container conversation.",
        "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
        "annotations":{"readOnlyHint":true,"openWorldHint":false}
    })];
    list.extend(tools.into_values().cloned());
    json!({"jsonrpc":"2.0","id":id,"result":{"tools":list}})
}

fn is_read_only_tool(tool: &Value) -> bool {
    tool["annotations"]["readOnlyHint"].as_bool() == Some(true)
        && tool["name"].as_str() != Some("work_source_capture")
}

fn is_allowed_read_only_call(request: &Value, schemas: &[Value]) -> bool {
    let Some(name) = request["params"]["name"].as_str() else { return false; };
    name == "service_info"
        || schemas.iter().any(|t| t["name"].as_str() == Some(name) && is_read_only_tool(t))
}

fn unidentified(id: Value, refusal: Refusal) -> Value {
    let message = match refusal {
        Refusal::CodexThreadRequired => {
            "Missing native threadId metadata on a shared Codex channel. Retry from an active Codex thread."
        }
        Refusal::CodexRolloutMissing => {
            "Codex has no open rollout file for this thread yet. Retry after the first turn starts."
        }
        Refusal::CodexRolloutUnproven => {
            "Checklist could not verify the held Codex rollout file (changed, unreadable, or outside bounds). Retry the call once the rollout settles."
        }
        Refusal::CodexWorkspaceMismatch => {
            "The Codex rollout workspace no longer matches this channel's approved workspace. Start a thread in the target workspace."
        }
        Refusal::AmbiguousSession => {
            "More than one live conversation matched this call. Start a fresh conversation and retry."
        }
        _ => {
            "Missing verified conversation proof (transcript, rollout, or Antigravity conversation database). Retry from an active provider turn."
        }
    };
    reject(id, refusal.code(), message)
}

fn reject(id: Value, code: &str, message: &str) -> Value {
    tool_error(id, code, message, None)
}

#[cfg(test)]
mod tests;
