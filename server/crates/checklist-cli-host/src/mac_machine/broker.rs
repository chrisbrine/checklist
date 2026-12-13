use super::{MacStore, Workload};
use crate::shim::supervised::{LOCAL_PROVIDER, write_mode};
use checklist_cli_native_proof::macos::conversation::Conversation;
use checklist_client::commands::mcp::channel::SourceCapture;
use checklist_client::commands::{
    BrokerBinding, Machine,
    mcp::{
        channel::{
            BrokerIo, Disposition, SharedEnrollment, broker_deadline, cancel_request, read_value,
        },
        host_thread, rpc_error, tool_error,
    },
};

use serde_json::{Value, json};
use std::{collections::BTreeMap, io, sync::Arc, time::Duration};
use tokio::{io::BufReader, net::UnixStream, time::timeout};
use uuid::Uuid;

pub trait Peer: Sync {
    fn check(&self) -> io::Result<()>;
    fn conversation(&self, thread: Option<Uuid>) -> Option<Conversation>;
    fn source(&self, binding: &BrokerBinding) -> io::Result<Option<Arc<dyn SourceCapture>>>;
}

struct Channel<'a> {
    store: &'a MacStore,
    peer: &'a dyn Peer,
    initial: BrokerBinding,
}

struct Active<'a> {
    _lease: Workload<'a>,
    pin: Conversation,
    machine: Machine,
    session: SharedEnrollment,
}

pub async fn serve_provider(
    mut stream: UnixStream,
    store: &MacStore,
    initial: BrokerBinding,
    peer: &impl Peer,
) -> io::Result<()> {
    let channel = Channel {
        store,
        initial,
        peer,
    };
    write_mode(&stream, LOCAL_PROVIDER, || peer.check()).await?;
    let (input, mut output) = stream.split();
    let mut input = BufReader::new(input);
    let hello = timeout(Duration::from_secs(30), read_value(&mut input)).await??;
    if hello != json!({"origin":store.origin()}) {
        return Err(io::Error::other("Mac provider origin changed"));
    }
    let mut rpc = BrokerIo::new(&mut input, &mut output);
    rpc.reply(&json!({"ready":true})).await?;
    channel.run(&mut rpc).await
}

type Rpc<'a, 'b> =
    BrokerIo<'a, BufReader<tokio::net::unix::ReadHalf<'b>>, tokio::net::unix::WriteHalf<'b>>;

impl<'a> Channel<'a> {
    async fn run(&self, rpc: &mut Rpc<'_, '_>) -> io::Result<()> {
        let mut sessions = BTreeMap::new();
        while let Some(request) = rpc.next_request().await? {
            if request == cancel_request(&request["cancel_request_id"]) {
                continue;
            }
            self.peer.check()?;
            let id = request["id"].clone();
            let reply = match request["method"].as_str() {
                Some("tools/list") => self.catalog(id)?,
                Some("tools/call") => {
                    let Some(reply) = self.call(rpc, &mut sessions, request).await? else {
                        break;
                    };
                    reply
                }
                _ => rpc_error(id, -32601, "Method not found"),
            };
            rpc.reply(&reply).await?;
        }
        Ok(())
    }

    fn catalog(&self, id: Value) -> io::Result<Value> {
        let catalog = self.store.catalogs.lock().map_err(|_| unavailable())?;
        let tools = catalog.get(&self.initial.workspace_id).cloned().unwrap_or_else(|| vec![json!({
            "name":"service_info",
            "description":"Connect this active Mac conversation to Checklist, then refresh the MCP tools.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
            "annotations":{"readOnlyHint":true,"openWorldHint":false}
        })]);
        Ok(json!({"jsonrpc":"2.0","id":id,"result":{"tools":tools}}))
    }

    async fn call(
        &self,
        rpc: &mut Rpc<'_, '_>,
        sessions: &mut BTreeMap<Uuid, Active<'a>>,
        request: Value,
    ) -> io::Result<Option<Value>> {
        let id = request["id"].clone();
        let deadline = broker_deadline(&request).ok_or_else(unavailable)?;
        let thread = host_thread(&serde_json::to_vec(&request)?)?;
        let Some(pin) = self.peer.conversation(thread) else {
            return Ok(Some(tool_error(
                id,
                "NO_SESSION_ID",
                "Checklist could not verify this Mac conversation. Use an active turn in the approved workspace. Codex needs host thread metadata and an open rollout. Gemini needs one open conversation database.",
                None,
            )));
        };
        let mut verify = async |renew| self.verify(thread, pin, renew).await;
        let active = self.select(sessions, thread, pin).await?;
        let result = active
            .session
            .exchange(&mut active.machine, rpc, &mut verify, request, deadline)
            .await?;
        let Some((reply, disposition)) = result else {
            return Ok(None);
        };
        if disposition != Disposition::Continue {
            rpc.reply(&reply).await?;
            return Ok(None);
        }
        Ok(Some(reply))
    }

    async fn select<'s>(
        &self,
        sessions: &'s mut BTreeMap<Uuid, Active<'a>>,
        thread: Option<Uuid>,
        pin: Conversation,
    ) -> io::Result<&'s mut Active<'a>> {
        if !sessions.contains_key(&pin.id) && sessions.len() >= 32 {
            return Err(unavailable());
        }
        let active = match sessions.entry(pin.id) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let active = self.enroll(thread, pin).await?;
                entry.insert(active)
            }
        };
        if active.pin != pin {
            return Err(unavailable());
        }
        Ok(active)
    }

    async fn verify(
        &self,
        thread: Option<Uuid>,
        pin: Conversation,
        renew: bool,
    ) -> io::Result<Option<Value>> {
        let credentials = if renew {
            Some(self.store.credentials().await?)
        } else {
            None
        };
        self.peer.check()?;
        if self.peer.conversation(thread) != Some(pin) {
            return Err(unavailable());
        }
        Ok(credentials)
    }

    async fn enroll(&self, thread: Option<Uuid>, pin: Conversation) -> io::Result<Active<'a>> {
        let lease = self.store.claim_peer(pin.id)?;
        let machine = self.store.wake_machine().await?;
        let mut binding = self.initial.clone();
        binding.conversation = pin.id.to_string();
        let source = self.peer.source(&binding)?;
        let mut verify = async |renew| self.verify(thread, pin, renew).await;
        let mut session = SharedEnrollment::enroll(&machine, &binding, &mut verify, source)
            .await
            .map_err(io::Error::other)?;
        let tools = session
            .discover(&mut verify)
            .await
            .map_err(io::Error::other)?;
        self.peer.check()?;
        self.store
            .catalogs
            .lock()
            .map_err(|_| unavailable())?
            .insert(binding.workspace_id, tools);
        Ok(Active {
            _lease: lease,
            pin,
            machine,
            session,
        })
    }
}

fn unavailable() -> io::Error {
    io::Error::other("Mac conversation proof or broker unavailable")
}
