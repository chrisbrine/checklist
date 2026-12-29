//! Enrollment, capacity eviction, supervisor recheck, and call execution for the container broker.

use super::{
    CONVERSATION_LIMIT, Enrolled, Enrollment, Host,
    catalog::{Announced, is_allowed_read_only_call},
    refusal::{deadline_expired, enrollment_refusal, reject},
    *,
};
use crate::{FolderNotice, workspace_bind};
use checklist_client::commands::mcp::channel::broker_deadline;

fn cancelled(id: Value) -> Value {
    rpc_error(id, REQUEST_CANCELLED, "Checklist request cancelled.")
}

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
        BeforeDispatch::Cancelled => cancelled(id.clone()),
        BeforeDispatch::Expired => deadline_expired(id.clone()),
    };
    Ok(ControlFlow::Break(Some((reply, Disposition::Continue))))
}

pub(super) async fn enroll_conversation<H: Host>(
    host: &mut H,
    io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
    (enrolled, announced): (&mut Enrollments<H::Session>, &mut Announced),
    conversation: &ConversationTarget,
    (id, deadline): (&Value, Instant),
) -> io::Result<ControlFlow<Option<BrokerReply>>> {
    let held = enrolled.len();
    if let Some(status) = evict_for_capacity(host, enrolled, announced, deadline) {
        let reason = format!("channel_capacity: {} enrolled ({status})", enrolled.len());
        let reply = enrollment_refusal(id.clone(), reason);
        return Ok(ControlFlow::Break(Some((reply, Disposition::Continue))));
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
        let reply = announced.mark_change(host, enrolled, reply, evicted);
        return Ok(ControlFlow::Break(reply));
    }
    announced.enrolled(host, conversation.conversation);
    Ok(ControlFlow::Continue(()))
}

pub(super) async fn execute_enrolled<H: Host>(
    host: &mut H,
    io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
    enrolled: &mut Enrollments<H::Session>,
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
    let tool = request["params"]["name"].as_str().map(str::to_owned);
    let mut reply = host
        .exchange(&mut entry.session, io, request, deadline)
        .await?;
    if let (Some(tool), Some((reply, _))) = (tool, &mut reply) {
        note_folder(enrolled, conversation, &tool, reply);
    }
    if matches!(reply, Some((_, Disposition::Revoked)))
        && let Some(mut entry) = enrolled.remove(conversation)
    {
        host.revoke(&mut entry.session);
    }
    Ok(reply)
}

/// Tell the agent about a folder without a usable binding, and keep that up to date after a
/// bind on this channel (CL-1027).
fn note_folder<S>(
    enrolled: &mut Enrollments<S>,
    conversation: &ConversationTarget,
    tool: &str,
    reply: &mut Value,
) {
    if tool == workspace_bind::TOOL && reply["result"]["isError"] == false {
        let notices = enrolled.values_mut().map(|entry| &mut entry.tools.folder);
        notices.flatten().for_each(FolderNotice::bound_now);
    }
    let notice = enrolled.get(conversation);
    if let Some(notice) = notice.and_then(|entry| entry.tools.folder.as_ref()) {
        notice.attach(tool, reply);
    }
}

pub(super) async fn finalize_call<H: Host>(
    host: &H,
    (enrolled, announced): (&Enrollments<H::Session>, &mut Announced),
    conversation: Uuid,
    (enrolling, service_info): (bool, bool),
    mut reply: Option<BrokerReply>,
) -> Option<BrokerReply> {
    let revoked = matches!(reply, Some((_, Disposition::Revoked)));
    if revoked {
        announced.forget_if_absent(host, conversation, enrolled);
    }
    if reply.is_some() && (service_info || enrolling || revoked || announced.has_pending()) {
        host.prepare_discovery().await;
    }
    let target = service_info.then_some(conversation);
    announced.guide(host, enrolled, reply.as_mut(), target);
    announced.mark_change(host, enrolled, reply, enrolling || revoked)
}

fn evict_for_capacity<H: Host>(
    host: &H,
    enrolled: &mut Enrollments<H::Session>,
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
    enrolled: &mut Enrollments<H::Session>,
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
    enrolled: &mut Enrollments<S>,
    conversation: ConversationTarget,
    outcome: Enrollment<S>,
    id: &Value,
) -> ControlFlow<Option<BrokerReply>> {
    let reply = match outcome {
        BeforeDispatch::Finished(Ok((session, tools))) => {
            let discovered = enrolled.values().map(|entry| entry.discovered + 1).max();
            let discovered = discovered.unwrap_or_default();
            let entry = Enrolled {
                session,
                tools,
                discovered,
            };
            enrolled.insert(conversation, entry);
            return ControlFlow::Continue(());
        }
        BeforeDispatch::Finished(Err(refusal)) => match refusal.folder {
            Some(notice) => notice.stopped(id.clone()),
            None => enrollment_refusal(id.clone(), refusal.reason),
        },
        BeforeDispatch::Closed => return ControlFlow::Break(None),
        BeforeDispatch::Cancelled => cancelled(id.clone()),
        BeforeDispatch::Expired => deadline_expired(id.clone()),
    };
    ControlFlow::Break(Some((reply, Disposition::Continue)))
}
