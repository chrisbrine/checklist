//! The container broker: one channel can carry calls from several conversations.
//!
//! Each `tools/call` names its conversation (the Claude session or the Codex thread
//! that the host finds for the call). The broker enrolls each conversation once, at
//! its first call, and keeps its session for later calls. Before the first enrollment
//! the catalog offers `service_info` and the host's stored catalog of the workspace,
//! because Codex lists the tools only once, when its session starts. The host rechecks
//! the channel before each dispatch; a failed check closes the channel.

mod catalog;
mod dispatch;
mod refusal;

use crate::{ConversationTarget, Refusal, Tools};
use catalog::Announced;
use checklist_client::commands::mcp::{
    channel::{BeforeDispatch, BrokerIo, BrokerReply, Disposition, cancel_request, read_value},
    listing::{DeclaredSnapshot, REQUEST_CANCELLED},
    rpc_error,
};
#[cfg(test)]
use dispatch::capacity_failure;
use dispatch::{
    enroll_conversation, execute_enrolled, finalize_call, recheck_channel, request_deadline,
};
use refusal::unidentified;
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
    fn recheck(&self) -> impl Future<Output = Result<(), Refusal>>;

    /// Refresh off-thread discovery verification before listing tools on shared channels.
    fn prepare_discovery(&self) -> impl Future<Output = ()> {
        std::future::ready(())
    }

    fn discovery_current(&self) -> bool {
        true
    }

    /// Declared tool listings persisted for this channel across a host restart, and
    /// whether the shim reconnected after a host loss (CL-701).
    fn declared_catalog(&self) -> (DeclaredSnapshot, bool) {
        (DeclaredSnapshot::default(), false)
    }

    /// Persist this channel's declared tool listings for reconnect guidance (CL-701).
    fn remember_declared(&self, _snapshot: DeclaredSnapshot) {}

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
    let mut announced = Announced::restored(host);
    while let Some(request) = io.next_request().await? {
        if request == cancel_request(&request["cancel_request_id"]) {
            // A cancel that comes after the reply means that the shim dropped it.
            announced.reply_dropped(host, &request["cancel_request_id"]);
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
        Some("tools/list") => {
            host.prepare_discovery().await;
            return respond(announced.list(host, id, enrolled));
        }
        Some("tools/call") => {}
        _ => return respond(rpc_error(id, -32601, "Method not found")),
    }
    if let ControlFlow::Break(reply) = recheck_channel(host, io, &id, deadline).await? {
        return Ok(reply);
    }
    let conversation = match host.conversation(&request) {
        Ok(conversation) => conversation,
        Err(refusal) => return respond(unidentified(id, refusal)),
    };
    let enrolling = !enrolled.contains_key(&conversation);
    if enrolling
        && let ControlFlow::Break(reply) = enroll_conversation(
            host,
            io,
            (enrolled, announced),
            &conversation,
            (&id, deadline),
        )
        .await?
    {
        return Ok(reply);
    }
    let service_info = request["params"]["name"] == "service_info";
    let reply = execute_enrolled(host, io, enrolled, &conversation, request, deadline).await?;
    Ok(finalize_call(
        host,
        (enrolled, announced),
        conversation.conversation,
        (enrolling, service_info),
        reply,
    )
    .await)
}

#[cfg(test)]
mod tests;
