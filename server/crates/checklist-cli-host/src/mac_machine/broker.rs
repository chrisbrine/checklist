use super::{MacStore, Workload};
use crate::mac_session_pool::evict_for_capacity;
use crate::shim::supervised::{LOCAL_PROVIDER, write_mode};
use checklist_cli_native_proof::macos::conversation::Conversation;
use checklist_client::broker_catalog::{self as cat, mac_unavailable};
use checklist_client::commands::mcp::{
    channel as ch, host_thread_value, listing::Announced, rpc_error,
};
use checklist_client::commands::{BrokerBinding, Machine};
use serde_json::{Value, json};
use std::collections::{BTreeMap, btree_map::Entry};
use std::future::Future;
use std::time::{Duration, Instant};
use std::{io, sync::Arc};
use tokio::{io::BufReader, net::UnixStream, time::timeout};
use uuid::Uuid;

pub trait Peer: Send + Sync {
    fn check(&self) -> impl Future<Output = io::Result<()>> + Send;
    fn conversation(&self, thread: Option<Uuid>) -> Option<Conversation>;
    fn source(&self, binding: &BrokerBinding) -> io::Result<Option<Arc<dyn ch::SourceCapture>>>;
}
struct Channel<P: Peer + 'static> {
    store: Arc<MacStore>,
    peer: Arc<P>,
    initial: BrokerBinding,
}
struct Active<'a> {
    _lease: Workload<'a>,
    pin: Conversation,
    machine: Machine,
    session: ch::SharedEnrollment,
    tools: Vec<Value>,
    last_used: Instant,
}
type Sessions<'a> = BTreeMap<Uuid, Active<'a>>;
type State<'a, 'b> = (&'b mut Sessions<'a>, &'b mut Announced);
type Pin = (Option<Uuid>, Conversation);
type Out = io::Result<Option<Value>>;
type Rpc<'a, 'b> =
    ch::BrokerIo<'a, BufReader<tokio::net::unix::ReadHalf<'b>>, tokio::net::unix::WriteHalf<'b>>;

pub async fn serve_provider<P: Peer + 'static>(
    mut stream: UnixStream,
    store: Arc<MacStore>,
    initial: BrokerBinding,
    peer: Arc<P>,
) -> io::Result<()> {
    let channel = Channel {
        store,
        initial,
        peer,
    };
    channel.peer.check().await?;
    write_mode(&stream, LOCAL_PROVIDER, || Ok(())).await?;
    channel.peer.check().await?;
    let (input, mut output) = stream.split();
    let mut input = BufReader::new(input);
    let hello = timeout(Duration::from_secs(30), ch::read_value(&mut input)).await??;
    cat::check_origin_hello(&hello, channel.store.origin())?;
    let mut rpc = ch::BrokerIo::new(&mut input, &mut output);
    rpc.reply(&json!({"ready":true})).await?;
    channel.run(&mut rpc).await
}
impl<P: Peer + 'static> Channel<P> {
    async fn run(&self, rpc: &mut Rpc<'_, '_>) -> io::Result<()> {
        let (mut sessions, mut ann) = (BTreeMap::new(), Announced::default());
        while let Some(req) = rpc.next_request().await? {
            if req == ch::cancel_request(&req["cancel_request_id"]) {
                ann.reply_dropped(&req["cancel_request_id"]);
                continue;
            }
            self.peer.check().await?;
            let id = req["id"].clone();
            let reply = match req["method"].as_str() {
                Some("tools/list") => self.catalog((&mut sessions, &mut ann), &req, id).await?,
                Some("tools/call") => match self.call(rpc, (&mut sessions, &mut ann), req).await? {
                    Some(r) => r,
                    None => break,
                },
                _ => rpc_error(id, -32601, "Method not found"),
            };
            rpc.reply(&reply).await?;
        }
        Ok(())
    }
    async fn catalog<'a>(
        &'a self,
        (s, a): State<'a, '_>,
        req: &Value,
        id: Value,
    ) -> io::Result<Value> {
        let thread = host_thread_value(req)?;
        let pin = self
            .peer
            .conversation(thread)
            .filter(|p| s.contains_key(&p.id));
        let tools = match pin {
            Some(pin) => self.refresh(s, (thread, pin)).await?,
            None => cat::read_cached_tools(&self.store.catalogs, &self.initial.workspace_id)?,
        };
        Ok(cat::record_listed(a, &id, pin.map(|p| p.id), &tools))
    }
    async fn refresh<'a>(&'a self, s: &mut Sessions<'a>, (t, pin): Pin) -> io::Result<Vec<Value>> {
        let cur = s
            .get_mut(&pin.id)
            .filter(|a| a.pin == pin)
            .ok_or_else(mac_unavailable)?;
        cur.last_used = Instant::now();
        let (store, peer) = (Arc::clone(&self.store), Arc::clone(&self.peer));
        let mut v = move |r| verify_current(Arc::clone(&store), Arc::clone(&peer), (t, pin), r);
        let err = io::Error::other;
        cur.session
            .refresh_if_due(&cur.machine, &mut v)
            .await
            .map_err(err)?;
        let tools = cat::sanitize_tools(cur.session.discover(&mut v).await.map_err(err)?);
        cur.tools = tools.clone();
        let ws = self.initial.workspace_id.clone();
        cat::cache_workspace_tools(&self.store.catalogs, ws, tools.clone())?;
        Ok(tools)
    }
    async fn call<'a>(&'a self, rpc: &mut Rpc<'_, '_>, (s, a): State<'a, '_>, req: Value) -> Out {
        let id = req["id"].clone();
        let deadline = ch::broker_deadline(&req).ok_or_else(mac_unavailable)?;
        let thread = host_thread_value(&req)?;
        let Some(pin) = self.peer.conversation(thread) else {
            return Ok(Some(cat::no_mac_session_error(id)));
        };
        let (new_s, info) = (
            !s.contains_key(&pin.id),
            req["params"]["name"] == "service_info",
        );
        let (store, peer) = (Arc::clone(&self.store), Arc::clone(&self.peer));
        let v = move |r| verify_current(Arc::clone(&store), Arc::clone(&peer), (thread, pin), r);
        let cur = self.select(s, a, (thread, pin)).await?;
        if new_s {
            a.enrolled(pin.id);
        }
        let m = &mut cur.machine;
        let Some(out) = cur.session.exchange(m, rpc, v, req, deadline).await? else {
            return Ok(None);
        };
        finish_call(rpc, (s, a), pin.id, (new_s, info), out).await
    }
    async fn select<'a, 's>(
        &'a self,
        s: &'s mut Sessions<'a>,
        a: &mut Announced,
        (t, pin): Pin,
    ) -> io::Result<&'s mut Active<'a>> {
        let ev = evict_for_capacity(s, pin.id, Instant::now(), |e| {
            e.session
                .can_release_checkout()
                .then(|| (e.session.expired(), e.last_used))
        });
        for id in ev.map_err(|()| mac_unavailable())? {
            a.forget(id);
        }
        let cur = match s.entry(pin.id) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => e.insert(self.enroll((t, pin)).await?),
        };
        cur.last_used = Instant::now();
        (cur.pin == pin).then_some(cur).ok_or_else(mac_unavailable)
    }
    async fn enroll<'a>(&'a self, (thread, pin): Pin) -> io::Result<Active<'a>> {
        let lease = self.store.claim_peer(pin.id)?;
        let machine = self.store.wake_machine().await?;
        let mut binding = self.initial.clone();
        binding.conversation = pin.id.to_string();
        let source = self.peer.source(&binding)?;
        let (store, peer) = (Arc::clone(&self.store), Arc::clone(&self.peer));
        let mut v =
            move |r| verify_current(Arc::clone(&store), Arc::clone(&peer), (thread, pin), r);
        let err = io::Error::other;
        let mut sess = ch::SharedEnrollment::enroll(&machine, &binding, &mut v, source)
            .await
            .map_err(err)?;
        let tools = cat::sanitize_tools(sess.discover(&mut v).await.map_err(err)?);
        self.peer.check().await?;
        cat::cache_workspace_tools(&self.store.catalogs, binding.workspace_id, tools.clone())?;
        Ok(Active {
            _lease: lease,
            pin,
            machine,
            session: sess,
            tools,
            last_used: Instant::now(),
        })
    }
}
async fn verify_current<P: Peer>(
    store: Arc<MacStore>,
    peer: Arc<P>,
    (t, pin): Pin,
    renew: bool,
) -> io::Result<Option<Value>> {
    let creds = if renew {
        Some(store.credentials().await?)
    } else {
        None
    };
    peer.check().await?;
    let matched = peer.conversation(t) == Some(pin);
    matched.then_some(creds).ok_or_else(mac_unavailable)
}
async fn finish_call(
    rpc: &mut Rpc<'_, '_>,
    (s, a): State<'_, '_>,
    pin_id: Uuid,
    flags: (bool, bool),
    (mut reply, disp): (Value, ch::Disposition),
) -> Out {
    if disp != ch::Disposition::Continue {
        s.remove(&pin_id);
        let tools = s.values().map(|e| e.tools.as_slice());
        cat::mark_revoked_reply(a, &mut reply, pin_id, tools);
        rpc.reply(&reply).await?;
        return Ok(None);
    }
    if let Some(cur) = s.get(&pin_id) {
        cat::decorate_local_reply(a, &mut reply, pin_id, flags, &cur.tools);
    }
    Ok(Some(reply))
}
