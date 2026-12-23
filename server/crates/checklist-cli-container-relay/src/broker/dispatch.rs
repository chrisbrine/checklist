//! Enrollment, capacity eviction, supervisor recheck, and call execution for the container broker.

use super::{
    CONVERSATION_LIMIT, Enrolled, Enrollment, Host,
    catalog::{Announced, is_allowed_read_only_call},
    refusal::{deadline_expired, enrollment_refusal, reject},
    *,
};
use checklist_client::commands::mcp::channel::broker_deadline;

pub(super) fn request_deadline(request: &Value, id: &Value) -> Result<Instant, Value> {
    if request["jsonrpc"] != "2.0" || !(id.is_string() || id.is_i64() || id.is_u64()) {
        return Err(rpc_error(id.clone(), -32600, "Invalid Request"));
    }
    broker_deadline(request).ok_or_else(|| deadline_expired(id.clone()))
}

pub(super) async fn recheck_channel<H: Host>(
    host: &H,
    io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
    id: &Value,
    deadline: Instant,
) -> io::Result<ControlFlow<Option<BrokerReply>>> {
    let reply = match io.before_dispatch(id, deadline, host.recheck()).await? {
        BeforeDispatch::Finished(Ok(())) => return Ok(ControlFlow::Continue(())),
        BeforeDispatch::Finished(Err(Refusal::Unavailable)) if host.recovers() => reject(
            id.clone(),
            "HOST_UNAVAILABLE",
            "Checklist did not send this call, because it could not verify the channel. Send it again.",
        ),
        BeforeDispatch::Finished(Err(refusal)) => {
            let reply = reject(
                id.clone(),
                refusal.code(),
                "Checklist did not send this call and closed this container channel. Connect the Checklist MCP server again.",
            );
            return Ok(ControlFlow::Break(Some((reply, Disposition::Closing))));
        }
        BeforeDispatch::Closed => return Ok(ControlFlow::Break(None)),
        BeforeDispatch::Cancelled => rpc_error(
            id.clone(),
            REQUEST_CANCELLED,
            "Checklist request cancelled.",
        ),
        BeforeDispatch::Expired => deadline_expired(id.clone()),
    };
    Ok(ControlFlow::Break(Some((reply, Disposition::Continue))))
}

pub(super) async fn enroll_conversation<H: Host>(
    host: &mut H,
    io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
    (enrolled, announced): (
        &mut BTreeMap<ConversationTarget, Enrolled<H::Session>>,
        &mut Announced,
    ),
    conversation: &ConversationTarget,
    (id, deadline): (&Value, Instant),
) -> io::Result<ControlFlow<Option<BrokerReply>>> {
    let held = enrolled.len();
    if let Some(status) = evict_for_capacity(host, enrolled, announced, deadline) {
        let reason = format!("channel_capacity: {} enrolled ({status})", enrolled.len());
        return Ok(ControlFlow::Break(Some((
            enrollment_refusal(id.clone(), reason),
            Disposition::Continue,
        ))));
    }
    let outcome = host.enroll(conversation, io, (id, deadline)).await?;
    if let ControlFlow::Break(reply) =
        retain_enrollment(enrolled, conversation.clone(), outcome, id)
    {
        // An enrollment that failed after an eviction still changed the list.
        let evicted = enrolled.len() < held;
        if reply.is_some() && (evicted || announced.has_pending()) {
            host.prepare_discovery().await;
        }
        return Ok(ControlFlow::Break(
            announced.mark_change(host, enrolled, reply, evicted),
        ));
    }
    announced.enrolled(host, conversation.conversation);
    Ok(ControlFlow::Continue(()))
}

pub(super) async fn execute_enrolled<H: Host>(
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

pub(super) async fn finalize_call<H: Host>(
    host: &H,
    (enrolled, announced): (
        &BTreeMap<ConversationTarget, Enrolled<H::Session>>,
        &mut Announced,
    ),
    conversation: Uuid,
    (enrolling, service_info): (bool, bool),
    mut reply: Option<BrokerReply>,
) -> Option<BrokerReply> {
    let revoked = reply
        .as_ref()
        .is_some_and(|(_, disposition)| *disposition == Disposition::Revoked);
    if revoked {
        announced.forget_if_absent(host, conversation, enrolled);
    }
    if reply.is_some() && (service_info || enrolling || revoked || announced.has_pending()) {
        host.prepare_discovery().await;
    }
    announced.guide(host, enrolled, reply.as_mut(), service_info.then_some(conversation));
    announced.mark_change(host, enrolled, reply, enrolling || revoked)
}

fn evict_for_capacity<H: Host>(
    host: &H,
    enrolled: &mut BTreeMap<ConversationTarget, Enrolled<H::Session>>,
    announced: &mut Announced,
    deadline: Instant,
) -> Option<String> {
    if enrolled.len() < CONVERSATION_LIMIT {
        return None;
    }
    let before: BTreeSet<Uuid> = enrolled.keys().map(|target| target.conversation).collect();
    let failure = capacity_failure(host, enrolled, deadline);
    for conversation in before {
        announced.forget_if_absent(host, conversation, enrolled);
    }
    failure
}

pub(super) fn capacity_failure<H: Host>(
    host: &H,
    enrolled: &mut BTreeMap<ConversationTarget, Enrolled<H::Session>>,
    deadline: Instant,
) -> Option<String> {
    if enrolled.len() < CONVERSATION_LIMIT {
        return None;
    }
    let Some(held) = host.held_conversations(deadline) else {
        return Some("rollout inventory unavailable".into());
    };
    let (mut held_slots, mut detached_replay) = (0usize, 0usize);
    // Normal drop saves the enrollment for authenticated resume.
    enrolled.retain(|thread, entry| {
        let is_held = held.contains(&thread.conversation);
        let pinned = !is_held && !host.can_release_checkout(&mut entry.session);
        held_slots += usize::from(is_held);
        detached_replay += usize::from(pinned);
        is_held || pinned
    });
    (enrolled.len() >= CONVERSATION_LIMIT)
        .then(|| format!("held={held_slots}, detached_replay={detached_replay}"))
}

fn read_only_refusal(read_only: bool, id: &Value, request: &Value, tools: &Tools) -> Option<Value> {
    (read_only && !is_allowed_read_only_call(request, tools)).then(|| {
        reject(id.clone(), "READ_ONLY_CLI_CHANNEL", "Checklist did not send this call, because this container CLI channel is read-only. Run mutating tools from an active agent MCP session.")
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
