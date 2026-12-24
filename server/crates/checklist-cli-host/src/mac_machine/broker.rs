use super::{MacStore, Workload};
use crate::shim::supervised::{LOCAL_PROVIDER, write_mode};
use checklist_cli_native_proof::macos::conversation::Conversation;
use checklist_client::broker_catalog;
use checklist_client::commands::mcp::channel::SourceCapture;
use checklist_client::commands::{
    BrokerBinding, Machine,
    mcp::{
        channel::{
            BrokerIo, Disposition, SharedEnrollment, broker_deadline, cancel_request, read_value,
        },
        host_thread,
        listing::Announced,
        rpc_error,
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
    tools: Vec<Value>,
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
    broker_catalog::check_origin_hello(&hello, store.origin())?;
    let mut rpc = BrokerIo::new(&mut input, &mut output);
    rpc.reply(&json!({"ready":true})).await?;
    channel.run(&mut rpc).await
}

type Rpc<'a, 'b> =
    BrokerIo<'a, BufReader<tokio::net::unix::ReadHalf<'b>>, tokio::net::unix::WriteHalf<'b>>;

impl<'a> Channel<'a> {
    async fn run(&self, rpc: &mut Rpc<'_, '_>) -> io::Result<()> {
        let mut sessions = BTreeMap::new();
        let mut announced = Announced::default();
        while let Some(request) = rpc.next_request().await? {
            if request == cancel_request(&request["cancel_request_id"]) {
                announced.reply_dropped(&request["cancel_request_id"]);
                continue;
            }
            self.peer.check()?;
            let id = request["id"].clone();
            let reply = match request["method"].as_str() {
                Some("tools/list") => {
                    self.catalog(&mut sessions, &mut announced, &request, id)
                        .await?
                }
                Some("tools/call") => {
                    let Some(reply) = self
                        .call(rpc, &mut sessions, &mut announced, request)
                        .await?
                    else {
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

    async fn catalog(
        &self,
        sessions: &mut BTreeMap<Uuid, Active<'a>>,
        announced: &mut Announced,
        request: &Value,
        id: Value,
    ) -> io::Result<Value> {
        let thread = host_thread(&serde_json::to_vec(request)?)?;
        let pin = self
            .peer
            .conversation(thread)
            .filter(|p| sessions.contains_key(&p.id));
        let tools = match pin {
            Some(pin) => self.refresh_catalog(sessions, thread, pin).await?,
            None => {
                let stored = self.store.catalogs.lock().map_err(|_| unavailable())?;
                broker_catalog::stored_or_fallback(stored.get(&self.initial.workspace_id))
            }
        };
        Ok(broker_catalog::record_listed(
            announced,
            &id,
            pin.map(|p| p.id),
            &tools,
        ))
    }

    async fn refresh_catalog(
        &self,
        sessions: &mut BTreeMap<Uuid, Active<'a>>,
        thread: Option<Uuid>,
        pin: Conversation,
    ) -> io::Result<Vec<Value>> {
        let active = sessions.get_mut(&pin.id).ok_or_else(unavailable)?;
        let mut verify = async |renew| self.verify(thread, pin, renew).await;
        let discovered = active.session.discover(&mut verify).await;
        let tools = broker_catalog::sanitize_tools(discovered.map_err(io::Error::other)?);
        active.tools = tools.clone();
        self.store
            .catalogs
            .lock()
            .map_err(|_| unavailable())?
            .insert(self.initial.workspace_id.clone(), tools.clone());
        Ok(tools)
    }

    async fn call(
        &self,
        rpc: &mut Rpc<'_, '_>,
        sessions: &mut BTreeMap<Uuid, Active<'a>>,
        announced: &mut Announced,
        request: Value,
    ) -> io::Result<Option<Value>> {
        let id = request["id"].clone();
        let deadline = broker_deadline(&request).ok_or_else(unavailable)?;
        let thread = host_thread(&serde_json::to_vec(&request)?)?;
        let Some(pin) = self.peer.conversation(thread) else {
            return Ok(Some(broker_catalog::no_mac_session_error(id)));
        };
        let enrolling = !sessions.contains_key(&pin.id);
        let service_info = request["params"]["name"] == "service_info";
        let mut verify = async |renew| self.verify(thread, pin, renew).await;
        let active = self.select(sessions, thread, pin).await?;
        if enrolling {
            announced.enrolled(pin.id);
        }
        let result = active
            .session
            .exchange(&mut active.machine, rpc, &mut verify, request, deadline)
            .await?;
        let Some(outcome) = result else {
            return Ok(None);
        };
        finish_call(
            rpc,
            (sessions, announced),
            pin.id,
            (enrolling, service_info),
            outcome,
        )
        .await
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
        let tools = broker_catalog::sanitize_tools(
            session
                .discover(&mut verify)
                .await
                .map_err(io::Error::other)?,
        );
        self.peer.check()?;
        self.store
            .catalogs
            .lock()
            .map_err(|_| unavailable())?
            .insert(binding.workspace_id, tools.clone());
        Ok(Active {
            _lease: lease,
            pin,
            machine,
            session,
            tools,
        })
    }
}

async fn finish_call(
    rpc: &mut Rpc<'_, '_>,
    (sessions, announced): (&mut BTreeMap<Uuid, Active<'_>>, &mut Announced),
    pin_id: Uuid,
    flags: (bool, bool),
    (mut reply, disposition): (Value, Disposition),
) -> io::Result<Option<Value>> {
    if disposition != Disposition::Continue {
        sessions.remove(&pin_id);
        let remaining = sessions.values().map(|entry| entry.tools.as_slice());
        broker_catalog::mark_revoked_reply(announced, &mut reply, pin_id, remaining);
        rpc.reply(&reply).await?;
        return Ok(None);
    }
    if let Some(current) = sessions.get(&pin_id) {
        broker_catalog::decorate_local_reply(announced, &mut reply, pin_id, flags, &current.tools);
    }
    Ok(Some(reply))
}

fn unavailable() -> io::Error {
    io::Error::other("Mac conversation proof or broker unavailable")
}
