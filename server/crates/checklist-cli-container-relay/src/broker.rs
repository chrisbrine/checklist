//! The container broker: one channel can carry calls from several conversations (CL-742).

mod catalog;
mod dispatch;
mod refusal;

use crate::{ConversationTarget, EnrollRefusal, Refusal, Tools};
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
    sync::Mutex,
};
use tokio::{
    io::{AsyncBufRead, AsyncWrite},
    time::Instant,
};
use uuid::Uuid;

const CONVERSATION_LIMIT: usize = 64;
pub type Enrollment<S> = BeforeDispatch<Result<(S, Tools), EnrollRefusal>>;
pub type CallRefused = Box<dyn Fn(&'static str, std::time::Duration, &'static str) + Send + Sync>;

/// The host side of one admitted channel, running on the shared multi-threaded runtime.
pub trait Host {
    type Session;

    fn conversation(
        &self,
        request: &Value,
    ) -> impl Future<Output = Result<ConversationTarget, Refusal>>;
    fn waits_for_proof(&self, _request: &Value) -> bool {
        false
    }
    fn call_refused(&self) -> CallRefused {
        Box::new(|code, waited, reason| {
            eprintln!(
                "checklist-container-host: call refused code={code} waited={waited:?} reason={reason}"
            );
        })
    }
    fn recheck(&self) -> impl Future<Output = Result<(), Refusal>>;
    fn recovers(&self) -> bool {
        false
    }
    fn close(&self);
    fn prepare_discovery(&self) -> impl Future<Output = ()> {
        std::future::ready(())
    }
    fn discovery_current(&self) -> bool {
        true
    }
    fn declared_catalog(&self) -> (DeclaredSnapshot, bool) {
        (DeclaredSnapshot::default(), false)
    }
    fn remember_declared(&self, _snapshot: DeclaredSnapshot) {}
    fn stored_catalog(&self) -> Tools;
    fn git_capture_available(&self) -> bool;
    fn read_only(&self) -> bool {
        false
    }
    fn held_conversations(&self, deadline: Instant) -> Option<BTreeSet<Uuid>>;
    fn can_release_checkout(&self, session: &mut Self::Session) -> bool;
    fn enroll(
        &mut self,
        conversation: &ConversationTarget,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        window: (&Value, Instant),
    ) -> impl Future<Output = io::Result<Enrollment<Self::Session>>>;
    fn exchange(
        &mut self,
        session: &mut Self::Session,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        request: Value,
        deadline: Instant,
    ) -> impl Future<Output = io::Result<Option<BrokerReply>>>;
    fn revoke(&mut self, _session: &mut Self::Session) {}
}

type Enrollments<S> = BTreeMap<ConversationTarget, Enrolled<S>>;

struct Enrolled<S> {
    session: S,
    tools: Tools,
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
    let shared_writer = Mutex::new(writer);
    let (mut io_writer, mut list_writer) = (
        catalog::SharedWriter(&shared_writer),
        catalog::SharedWriter(&shared_writer),
    );
    let mut io = BrokerIo::new(reader, &mut io_writer);
    io.reply(&json!({"ready":true})).await?;
    let (mut enrolled, mut announced) = (BTreeMap::new(), Announced::restored(host));
    while let Some(request) = io.next_request().await? {
        if serve_request(
            host,
            &mut io,
            &mut list_writer,
            (&mut enrolled, &mut announced),
            request,
        )
        .await?
        .is_break()
        {
            return Ok(());
        }
    }
    Ok(())
}

async fn serve_request<H: Host>(
    host: &mut H,
    io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
    list_writer: &mut (impl AsyncWrite + Unpin),
    (enrolled, announced): (&mut Enrollments<H::Session>, &mut Announced),
    request: Value,
) -> io::Result<ControlFlow<()>> {
    if request == cancel_request(&request["cancel_request_id"]) {
        announced.reply_dropped(host, &request["cancel_request_id"]);
        return Ok(ControlFlow::Continue(()));
    }
    if request["method"].as_str() == Some("tools/list") {
        serve_tools_list(host, io, list_writer, (enrolled, announced), &request).await?;
        return Ok(ControlFlow::Continue(()));
    }
    let Some((reply, disposition)) = call(host, io, (enrolled, announced), request).await? else {
        return Ok(ControlFlow::Break(()));
    };
    io.reply(&reply).await?;
    Ok(if disposition == Disposition::Closing {
        ControlFlow::Break(())
    } else {
        ControlFlow::Continue(())
    })
}

async fn serve_tools_list<H: Host>(
    host: &H,
    io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
    writer: &mut (impl AsyncWrite + Unpin),
    (enrolled, announced): (&Enrollments<H::Session>, &mut Announced),
    request: &Value,
) -> io::Result<()> {
    if let Err(reply) = request_deadline(request, &request["id"]) {
        return io.reply(&reply).await;
    }
    host.prepare_discovery().await;
    let frame = announced.list_frame(host, &request["id"], enrolled)?;
    catalog::write_list_frame(writer, &frame).await
}

async fn call<H: Host>(
    host: &mut H,
    io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
    (enrolled, announced): (&mut Enrollments<H::Session>, &mut Announced),
    request: Value,
) -> io::Result<Option<BrokerReply>> {
    let id = request["id"].clone();
    let respond = |reply| Ok(Some((reply, Disposition::Continue)));
    let deadline = match request_deadline(&request, &id) {
        Ok(deadline) => deadline,
        Err(reply) => return respond(reply),
    };
    if request["method"].as_str() != Some("tools/call") {
        return respond(rpc_error(id, -32601, "Method not found"));
    }
    let conversation = match verify_and_prove(host, io, &request, &id, deadline).await? {
        ControlFlow::Continue(c) => c,
        ControlFlow::Break(reply) => return Ok(reply),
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

async fn verify_and_prove<H: Host>(
    host: &mut H,
    io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
    request: &Value,
    id: &Value,
    deadline: Instant,
) -> io::Result<ControlFlow<Option<BrokerReply>, ConversationTarget>> {
    let waited = if host.waits_for_proof(request) {
        Some(host.conversation(request).await)
    } else {
        None
    };
    if let Some(Err(refusal @ Refusal::ProofPending)) = waited {
        return Ok(ControlFlow::Break(Some((
            unidentified(id.clone(), refusal),
            Disposition::Continue,
        ))));
    }
    if let ControlFlow::Break(reply) = recheck_channel(host, io, id, deadline).await? {
        return Ok(ControlFlow::Break(reply));
    }
    let conversation = match waited {
        Some(result) => result,
        None => host.conversation(request).await,
    };
    match conversation {
        Ok(target) => Ok(ControlFlow::Continue(target)),
        Err(refusal) => Ok(ControlFlow::Break(Some((
            unidentified(id.clone(), refusal),
            Disposition::Continue,
        )))),
    }
}

#[cfg(test)]
mod proof_tests;
#[cfg(test)]
mod tests;
