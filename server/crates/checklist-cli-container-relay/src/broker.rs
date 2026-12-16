//! The container broker: one channel can carry calls from several conversations.
//!
//! Each `tools/call` names its conversation (the Claude session or the Codex thread
//! that the host finds for the call). The broker enrolls each conversation once, at
//! its first call, and keeps its session for later calls. Before the first enrollment
//! the catalog offers `service_info` and the host's stored catalog of the workspace,
//! because Codex lists the tools only once, when its session starts. The host rechecks
//! the channel before each dispatch; a failed check closes the channel.

mod catalog;
mod refusal;

use crate::{ConversationTarget, Refusal, Tools};
use catalog::{Announced, is_allowed_read_only_call};
use checklist_client::commands::mcp::{
    channel::{
        BeforeDispatch, BrokerIo, BrokerReply, Disposition, broker_deadline, cancel_request,
        read_value,
    },
    listing::REQUEST_CANCELLED,
    rpc_error,
};
use refusal::{deadline_expired, enrollment_refusal, reject, unidentified};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    ops::ControlFlow,
};
use tokio::{
    io::{AsyncBufRead, AsyncWrite},
    time::Instant,
};
use uuid::Uuid;

/// The most conversation enrollments one channel holds at once.
const CONVERSATION_LIMIT: usize = 64;

pub type Enrollment<S> = BeforeDispatch<Result<(S, Tools), Box<dyn std::fmt::Display>>>;

/// The host side of one admitted channel. The service uses a current-thread runtime.
pub trait Host {
    /// One enrolled conversation.
    type Session;

    /// The conversation that this `tools/call` belongs to.
    fn conversation(&self, request: &Value) -> Result<ConversationTarget, Refusal>;

    /// The shim, the provider and the pipe holders are unchanged.
    fn recheck(&self) -> Result<(), Refusal>;

    fn discovery_current(&self) -> bool {
        true
    }

    /// The tools that the last enrollment in this workspace read; empty before any.
    fn stored_catalog(&self) -> Tools;

    fn git_capture_available(&self) -> bool;

    /// True when this channel only admits read-only tool calls.
    fn read_only(&self) -> bool {
        false
    }

    /// Native conversations whose rollouts are still held on a shared channel.
    fn held_conversations(&self, deadline: Instant) -> Option<BTreeSet<Uuid>>;
    fn can_release_checkout(&self, session: &mut Self::Session) -> bool;

    /// Enroll the conversation and read its tool catalog. The shared part is already
    /// interned, so the broker keeps it as it is.
    fn enroll(
        &mut self,
        conversation: &ConversationTarget,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        window: (&Value, Instant),
    ) -> impl Future<Output = io::Result<Enrollment<Self::Session>>>;

    /// Send one call on an enrolled session. `None` ends the channel.
    fn exchange(
        &mut self,
        session: &mut Self::Session,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        request: Value,
        deadline: Instant,
    ) -> impl Future<Output = io::Result<Option<BrokerReply>>>;

    /// Mark an enrolled session as revoked so it is not reused on later channels.
    fn revoke(&mut self, _session: &mut Self::Session) {}
}

struct Enrolled<S> {
    session: S,
    tools: Tools,
    /// The order of discovery on this channel: a later enrollment read a newer catalog.
    discovered: u64,
}

/// Serve the broker end of a channel until the front end closes it.
pub async fn serve<H: Host>(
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
    let mut announced = Announced::default();
    while let Some(request) = io.next_request().await? {
        if request == cancel_request(&request["cancel_request_id"]) {
            // A cancel that comes after the reply means that the shim dropped it.
            announced.reply_dropped(&request["cancel_request_id"]);
            continue;
        }
        let channel = (&mut enrolled, &mut announced);
        let Some((reply, disposition)) = call(host, &mut io, channel, request).await? else {
            return Ok(());
        };
        io.reply(&reply).await?;
        if disposition == Disposition::Closing {
            return Ok(());
        }
    }
    Ok(())
}

/// Answer one request. A call that enrolls its conversation or loses its enrollment
/// marks its reply when the tools that the channel lists change.
async fn call<H: Host>(
    host: &mut H,
    io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
    (enrolled, announced): (
        &mut BTreeMap<ConversationTarget, Enrolled<H::Session>>,
        &mut Announced,
    ),
    request: Value,
) -> io::Result<Option<BrokerReply>> {
    let id = request["id"].clone();
    let respond = |reply| Ok(Some((reply, Disposition::Continue)));
    let deadline = match request_deadline(&request, &id) {
        Ok(deadline) => deadline,
        Err(reply) => return respond(reply),
    };
    match request["method"].as_str() {
        Some("tools/list") => return respond(announced.list(host, id, enrolled)),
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
    let enrolling = !enrolled.contains_key(&conversation);
    let held = enrolled.len();
    if enrolling {
        if let Some(status) = capacity_failure(host, enrolled, deadline) {
            let reason = format!("channel_capacity: {} enrolled ({status})", enrolled.len());
            return respond(enrollment_refusal(id, reason));
        }
        let outcome = host.enroll(&conversation, io, (&id, deadline)).await?;
        if let ControlFlow::Break(reply) =
            retain_enrollment(enrolled, conversation.clone(), outcome, &id)
        {
            // An enrollment that failed after an eviction still changed the list.
            let evicted = enrolled.len() < held;
            return Ok(announced.mark_change(host, enrolled, reply, evicted));
        }
        announced.enrolled(conversation.conversation, enrolled);
    }
    let service_info = request["params"]["name"] == "service_info";
    let mut reply = execute_enrolled(host, io, enrolled, &conversation, request, deadline).await?;
    let revoked = reply
        .as_ref()
        .is_some_and(|(_, disposition)| *disposition == Disposition::Revoked);
    let guided = service_info.then_some(conversation.conversation);
    announced.guide(host, enrolled, reply.as_mut(), guided);
    Ok(announced.mark_change(host, enrolled, reply, enrolling || revoked))
}

fn request_deadline(request: &Value, id: &Value) -> Result<Instant, Value> {
    if request["jsonrpc"] != "2.0" || !(id.is_string() || id.is_i64() || id.is_u64()) {
        return Err(rpc_error(id.clone(), -32600, "Invalid Request"));
    }
    broker_deadline(request).ok_or_else(|| deadline_expired(id.clone()))
}

fn capacity_failure<H: Host>(
    host: &H,
    enrolled: &mut BTreeMap<ConversationTarget, Enrolled<H::Session>>,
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
        held.contains(&thread.conversation) || !host.can_release_checkout(&mut entry.session)
    });
    (enrolled.len() >= CONVERSATION_LIMIT).then_some("held rollouts or local replay state")
}

async fn execute_enrolled<H: Host>(
    host: &mut H,
    io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
    enrolled: &mut BTreeMap<ConversationTarget, Enrolled<H::Session>>,
    conversation: &ConversationTarget,
    request: Value,
    deadline: Instant,
) -> io::Result<Option<BrokerReply>> {
    let id = request["id"].clone();
    let Some(entry) = enrolled.get_mut(conversation) else {
        return Err(io::Error::other(
            "Checklist broker lost its enrollment before dispatch",
        ));
    };
    if let Some(reply) = read_only_refusal(host.read_only(), &id, &request, &entry.tools) {
        return Ok(Some((reply, Disposition::Continue)));
    }
    let reply = host
        .exchange(&mut entry.session, io, request, deadline)
        .await?;
    if reply
        .as_ref()
        .is_some_and(|(_, disposition)| *disposition == Disposition::Revoked)
    {
        host.revoke(&mut entry.session);
        enrolled.remove(conversation);
    }
    Ok(reply)
}

fn read_only_refusal(read_only: bool, id: &Value, request: &Value, tools: &Tools) -> Option<Value> {
    (read_only && !is_allowed_read_only_call(request, tools)).then(|| {
        reject(id.clone(), "READ_ONLY_CLI_CHANNEL", "This container CLI channel is read-only. Run mutating tools from an active agent MCP session.")
    })
}

fn retain_enrollment<S>(
    enrolled: &mut BTreeMap<ConversationTarget, Enrolled<S>>,
    conversation: ConversationTarget,
    outcome: Enrollment<S>,
    id: &Value,
) -> ControlFlow<Option<BrokerReply>> {
    let reply = match outcome {
        BeforeDispatch::Finished(Ok((session, tools))) => {
            let discovered = enrolled.values().map(|entry| entry.discovered + 1).max();
            let discovered = discovered.unwrap_or_default();
            enrolled.insert(
                conversation,
                Enrolled {
                    session,
                    tools,
                    discovered,
                },
            );
            return ControlFlow::Continue(());
        }
        BeforeDispatch::Finished(Err(reason)) => enrollment_refusal(id.clone(), reason),
        BeforeDispatch::Closed => return ControlFlow::Break(None),
        BeforeDispatch::Cancelled => rpc_error(
            id.clone(),
            REQUEST_CANCELLED,
            "Checklist request cancelled.",
        ),
        BeforeDispatch::Expired => deadline_expired(id.clone()),
    };
    ControlFlow::Break(Some((reply, Disposition::Continue)))
}

#[cfg(test)]
mod tests;
