//! An app-owned shim can serve multiple independently proven threads.

use super::{SharedCandidate, SharedRequest};
use checklist_cli_native_proof::desktop::NativeRecipient;
use checklist_client::commands::{
    Machine, PendingConversationProof,
    mcp::{
        channel::{
            BeforeDispatch, BrokerIo, BrokerReply, CONVERSATION_PROOF_TOOL, Disposition,
            SharedEnrollment, SourceCapture, broker_deadline, cancel_request, proof_acceptance,
            proof_catalog,
        },
        host_thread, rpc_error, tool_error,
    },
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncWrite},
    time::{Instant, timeout},
};
use uuid::Uuid;

pub(super) const THREAD_LIMIT: usize = 16;
const PROOF_BUDGET: Duration = Duration::from_secs(6);

enum ProofOperation {
    AlreadyPending,
    Start,
    Redeem { attempt: Uuid, bytes: Vec<u8> },
}

struct Threads {
    pending: BTreeMap<Uuid, Pending>,
    enrolled: BTreeMap<Uuid, Admitted>,
}

struct Pending {
    proof: PendingConversationProof,
    attempt: Uuid,
    source: Option<Arc<dyn SourceCapture>>,
}

struct Admitted {
    session: SharedEnrollment,
    attempt: Uuid,
    schemas: Vec<Value>,
}

type HostReply = io::Result<Value>;

pub async fn serve_shared_channel(
    machine: &mut Machine,
    (reader, writer): (
        &mut (impl AsyncBufRead + Unpin),
        &mut (impl AsyncWrite + Unpin),
    ),
    mut host: impl AsyncFnMut(SharedRequest) -> HostReply,
    source: impl Fn(&SharedCandidate) -> io::Result<Option<Arc<dyn SourceCapture>>>,
) -> io::Result<()> {
    let mut io = BrokerIo::new(reader, writer);
    let mut state = Threads {
        pending: BTreeMap::new(),
        enrolled: BTreeMap::new(),
    };
    io.reply(&json!({"ready":true})).await?;
    while let Some(request) = io.next_request().await? {
        if request == cancel_request(&request["cancel_request_id"]) {
            continue;
        }
        let Some((reply, disposition)) = state
            .call(&mut io, machine, &mut host, &source, request)
            .await?
        else {
            return Ok(());
        };
        io.reply(&reply).await?;
        if disposition == Disposition::Closing {
            return Ok(());
        }
    }
    Ok(())
}

impl Threads {
    async fn call(
        &mut self,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        machine: &mut Machine,
        host: &mut impl AsyncFnMut(SharedRequest) -> HostReply,
        source: &impl Fn(&SharedCandidate) -> io::Result<Option<Arc<dyn SourceCapture>>>,
        request: Value,
    ) -> io::Result<Option<BrokerReply>> {
        let id = request["id"].clone();
        let respond = |reply| Ok(Some((reply, Disposition::Continue)));
        if request["jsonrpc"] != "2.0" || !(id.is_string() || id.is_i64() || id.is_u64()) {
            return respond(rpc_error(id, -32600, "Invalid Request"));
        }
        self.expire(host).await?;
        let Some(deadline) = broker_deadline(&request) else {
            return respond(reject(
                id,
                "CHECKLIST_UNAVAILABLE",
                "Checklist request expired.",
            ));
        };
        let proof = is_call(&request, CONVERSATION_PROOF_TOOL);
        let bytes = serde_json::to_vec(&request)?;
        let Ok(thread) = host_thread(&bytes) else {
            return respond(unauthorized(id));
        };
        if request["method"] == "tools/list" {
            return respond(self.catalog(id, thread));
        }
        let Some(thread) = thread else {
            return respond(unauthorized(id));
        };
        if proof || !self.enrolled.contains_key(&thread) {
            let reply = self
                .admission((io, machine), (host, source), thread, (request, deadline))
                .await?;
            return Ok(reply.map(|reply| (reply, Disposition::Continue)));
        }
        // A canceled provider operation may still need to drain its private
        // reply. Wait within this request's budget before starting authority checks.
        match io
            .before_dispatch(&id, deadline, host(SharedRequest::AwaitControl))
            .await?
        {
            BeforeDispatch::Closed => Ok(None),
            BeforeDispatch::Cancelled => respond(cancelled(id)),
            BeforeDispatch::Expired => respond(reject(
                id,
                "CHECKLIST_UNAVAILABLE",
                "Checklist broker is busy.",
            )),
            BeforeDispatch::Finished(result) => {
                result?;
                self.dispatch(machine, io, host, thread, (request, deadline))
                    .await
            }
        }
    }

    async fn admission(
        &mut self,
        (io, machine): (
            &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
            &mut Machine,
        ),
        (host, source): (
            &mut impl AsyncFnMut(SharedRequest) -> HostReply,
            &impl Fn(&SharedCandidate) -> io::Result<Option<Arc<dyn SourceCapture>>>,
        ),
        thread: Uuid,
        (request, deadline): (Value, Instant),
    ) -> io::Result<Option<Value>> {
        let id = request["id"].clone();
        let Some(operation) = self.proof_operation(thread, request)? else {
            return Ok(Some(unauthorized(id)));
        };
        let attempt = match &operation {
            ProofOperation::AlreadyPending => return Ok(Some(pending(id))),
            ProofOperation::Start => Uuid::new_v4(),
            ProofOperation::Redeem { attempt, .. } => *attempt,
        };
        let effect = self.prove(
            machine,
            (host, source),
            (thread, attempt),
            id.clone(),
            operation,
        );
        let reply = match io.before_dispatch(&id, deadline, effect).await? {
            BeforeDispatch::Finished(result) => return result.map(Some),
            BeforeDispatch::Closed => return Ok(None),
            BeforeDispatch::Cancelled => cancelled(id),
            BeforeDispatch::Expired => reject(
                id,
                "CHECKLIST_PROOF_UNAVAILABLE",
                "Checklist proof request expired.",
            ),
        };
        self.pending.remove(&thread);
        host(SharedRequest::Release { thread, attempt }).await?;
        Ok(Some(reply))
    }

    fn proof_operation(&self, thread: Uuid, request: Value) -> io::Result<Option<ProofOperation>> {
        if is_call(&request, CONVERSATION_PROOF_TOOL) {
            let mut proof_call = request;
            proof_call
                .as_object_mut()
                .ok_or_else(refused)?
                .remove("broker_deadline_ms");
            let bytes = serde_json::to_vec(&proof_call)?;
            return Ok(self
                .pending
                .get(&thread)
                .filter(|entry| entry.proof.reply_id(&bytes).is_ok())
                .map(|entry| ProofOperation::Redeem {
                    attempt: entry.attempt,
                    bytes,
                }));
        }
        if !is_call(&request, "service_info") || !empty_arguments(&request["params"]) {
            return Ok(None);
        }
        Ok(Some(if self.pending.contains_key(&thread) {
            ProofOperation::AlreadyPending
        } else {
            ProofOperation::Start
        }))
    }

    async fn expire(
        &mut self,
        host: &mut impl AsyncFnMut(SharedRequest) -> HostReply,
    ) -> io::Result<()> {
        let pending = self.pending.iter().filter_map(|(thread, entry)| {
            (entry.proof.deadline() <= Instant::now()).then_some((*thread, entry.attempt))
        });
        let enrolled = self.enrolled.iter().filter_map(|(thread, entry)| {
            entry.session.expired().then_some((*thread, entry.attempt))
        });
        let expired = pending.chain(enrolled).collect::<Vec<_>>();
        for (thread, attempt) in expired {
            self.pending.remove(&thread);
            self.enrolled.remove(&thread);
            host(SharedRequest::Release { thread, attempt }).await?;
        }
        Ok(())
    }

    async fn prove(
        &mut self,
        machine: &mut Machine,
        (host, source): (
            &mut impl AsyncFnMut(SharedRequest) -> HostReply,
            &impl Fn(&SharedCandidate) -> io::Result<Option<Arc<dyn SourceCapture>>>,
        ),
        (thread, attempt): (Uuid, Uuid),
        id: Value,
        operation: ProofOperation,
    ) -> HostReply {
        if let ProofOperation::Redeem { bytes, .. } = operation {
            return self.redeem(machine, host, thread, (id, bytes)).await;
        }
        if self.pending.len() + self.enrolled.len() >= THREAD_LIMIT {
            return Ok(reject(
                id,
                "CHECKLIST_UNAVAILABLE",
                "This connection is at its thread limit.",
            ));
        }
        let candidate = host(SharedRequest::Candidate { thread, attempt }).await?;
        let Some(candidate) = candidate.get("candidate") else {
            return Ok(reject(
                id,
                "CHECKLIST_THREAD_UNAVAILABLE",
                "Checklist could not verify an active Codex thread and its approved workspace.",
            ));
        };
        let candidate: SharedCandidate = serde_json::from_value(candidate.clone())?;
        let result = begin(machine, host, source, candidate, (thread, attempt)).await;
        match result {
            Ok(entry) => {
                self.pending.insert(thread, entry);
                Ok(pending(id))
            }
            Err(_) => {
                host(SharedRequest::Release { thread, attempt }).await?;
                Ok(reject(
                    id,
                    "CHECKLIST_PROOF_UNAVAILABLE",
                    "Checklist could not queue the conversation proof for this thread.",
                ))
            }
        }
    }

    async fn redeem(
        &mut self,
        machine: &Machine,
        host: &mut impl AsyncFnMut(SharedRequest) -> HostReply,
        thread: Uuid,
        (id, bytes): (Value, Vec<u8>),
    ) -> HostReply {
        let entry = self.pending.remove(&thread).expect("matching proof entry");
        let attempt = entry.attempt;
        let verify = || SharedRequest::Verify { thread, attempt };
        let result = machine
            .finish_conversation_proof(entry.proof, &bytes, async || {
                confirmed(host(verify()).await?)
            })
            .await;
        let Ok((reply, enrolled)) = result else {
            host(SharedRequest::Release { thread, attempt }).await?;
            return Ok(unauthorized(id));
        };
        let recipient = NativeRecipient::enrolled(&enrolled);
        let mut session = SharedEnrollment::new(enrolled, entry.source);
        let mut current = async |_| {
            confirmed(host(verify()).await?)?;
            Ok(None)
        };
        let schemas = session.discover(&mut current).await;
        let admitted = match schemas {
            Some(schemas)
                if confirmed(
                    host(SharedRequest::Admit {
                        thread,
                        attempt,
                        recipient,
                    })
                    .await?,
                )
                .is_ok() =>
            {
                schemas
            }
            _ => {
                host(SharedRequest::Release { thread, attempt }).await?;
                return Ok(reject(
                    id,
                    "CHECKLIST_PROOF_UNAVAILABLE",
                    "Checklist could not prepare this thread's tool catalog. Start proof again.",
                ));
            }
        };
        self.enrolled.insert(
            thread,
            Admitted {
                session,
                attempt,
                schemas: admitted,
            },
        );
        Ok(proof_acceptance(reply))
    }

    async fn dispatch(
        &mut self,
        machine: &mut Machine,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        host: &mut impl AsyncFnMut(SharedRequest) -> HostReply,
        thread: Uuid,
        (request, deadline): (Value, Instant),
    ) -> io::Result<Option<BrokerReply>> {
        let entry = self
            .enrolled
            .get_mut(&thread)
            .expect("selected enrolled thread");
        let attempt = entry.attempt;
        let verify = async |reenroll| verify_enrolled(host, (thread, attempt), reenroll).await;
        let result = entry
            .session
            .exchange(machine, io, verify, request, deadline)
            .await?;
        let Some((reply, disposition)) = result else {
            return Ok(None);
        };
        if disposition == Disposition::Revoked {
            self.enrolled.remove(&thread);
            host(SharedRequest::Release { thread, attempt }).await?;
        }
        Ok(Some((reply, disposition)))
    }

    fn catalog(&self, id: Value, thread: Option<Uuid>) -> Value {
        // Unscoped discovery uses only cached tool definitions and no credentials.
        let definitions = match thread {
            Some(thread) => self.enrolled.get(&thread).into_iter().collect::<Vec<_>>(),
            None => self.enrolled.values().collect(),
        };
        let mut tools = BTreeMap::new();
        let schemas = definitions
            .into_iter()
            .filter(|entry| !entry.session.expired())
            .flat_map(|entry| &entry.schemas);
        for (name, tool) in schemas.filter_map(named_tool) {
            tools.entry(name).or_insert(tool);
        }
        let mut reply = proof_catalog(id);
        let catalog = reply["result"]["tools"]
            .as_array_mut()
            .expect("proof catalog");
        catalog.push(json!({
            "name":"service_info",
            "description":"Read Checklist status or start proof for the current Codex app thread.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
            "annotations":{"readOnlyHint":true,"openWorldHint":false}
        }));
        catalog.extend(
            tools
                .into_iter()
                .filter(|(name, _)| !matches!(*name, "service_info" | CONVERSATION_PROOF_TOOL))
                .map(|(_, tool)| tool.clone()),
        );
        reply
    }
}

fn named_tool(tool: &Value) -> Option<(&str, &Value)> {
    Some((tool["name"].as_str()?, tool))
}

async fn verify_enrolled(
    host: &mut impl AsyncFnMut(SharedRequest) -> HostReply,
    (thread, attempt): (Uuid, Uuid),
    reenroll: bool,
) -> io::Result<Option<Value>> {
    if reenroll {
        return Err(refused());
    }
    confirmed(host(SharedRequest::Verify { thread, attempt }).await?)?;
    Ok(None)
}

async fn begin(
    machine: &mut Machine,
    host: &mut impl AsyncFnMut(SharedRequest) -> HostReply,
    source: &impl Fn(&SharedCandidate) -> io::Result<Option<Arc<dyn SourceCapture>>>,
    mut candidate: SharedCandidate,
    (thread, attempt): (Uuid, Uuid),
) -> io::Result<Pending> {
    let binding = &candidate.binding;
    if binding.conversation_proof_binding() != Some("host_thread_meta")
        || binding.conversation != thread.to_string()
        || candidate.target.delivery_attempt != attempt
    {
        return Err(refused());
    }
    let capture = source(&candidate)?;
    machine
        .update_machine_credentials(candidate.machine_credentials.take())
        .map_err(io::Error::other)?;
    let proof = timeout(
        PROOF_BUDGET,
        machine.issue_conversation_proof(binding, candidate.target, async || {
            confirmed(host(SharedRequest::Verify { thread, attempt }).await?)
        }),
    )
    .await??;
    let delivery = SharedRequest::Deliver {
        thread,
        attempt,
        sealed_challenge: proof.sealed_challenge().into(),
    };
    confirmed(host(delivery).await?)?;
    Ok(Pending {
        proof,
        attempt,
        source: capture,
    })
}

fn confirmed(reply: Value) -> io::Result<()> {
    (reply == json!({"current":true}))
        .then_some(())
        .ok_or_else(refused)
}

fn refused() -> io::Error {
    io::Error::other("Codex thread binding changed")
}

fn is_call(request: &Value, name: &str) -> bool {
    request["method"] == "tools/call" && request["params"]["name"] == name
}

fn empty_arguments(params: &Value) -> bool {
    params
        .get("arguments")
        .is_none_or(|args| args.as_object().is_some_and(|args| args.is_empty()))
}

fn pending(id: Value) -> Value {
    reject(
        id,
        "CHECKLIST_PROOF_PENDING",
        "Checklist queued a proof for this Codex thread. Return its challenge when it arrives.",
    )
}

fn unauthorized(id: Value) -> Value {
    reject(
        id,
        "NOT_AUTHORIZED",
        "This Codex thread has no verified Checklist enrollment.",
    )
}

fn cancelled(id: Value) -> Value {
    rpc_error(id, -32800, "Checklist request cancelled.")
}

fn reject(id: Value, code: &str, message: &str) -> Value {
    tool_error(id, code, message, None)
}
