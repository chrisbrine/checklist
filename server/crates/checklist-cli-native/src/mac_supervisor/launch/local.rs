mod worker;

use super::{ObservedShim, Store};
use crate::machine_host::mac_channel::local_workspace;
use checklist_cli_host::mac_machine::{
    Provider,
    broker::{Peer, serve_provider},
};
use checklist_cli_native_proof::macos::conversation::Conversation;
use checklist_client::commands::{BrokerBinding, mcp::channel::SourceCapture};
use std::{io, os::fd::AsFd, sync::Arc};
use tokio::{net::UnixStream, sync::Notify};
use uuid::Uuid;
pub(super) use worker::Worker;

struct Channel {
    stream: Arc<UnixStream>,
    store: Arc<Store>,
    shim: Arc<ObservedShim>,
    worker: Arc<Worker>,
    generation: Uuid,
    initial: BrokerBinding,
    claude: std::sync::OnceLock<Uuid>,
}

pub(super) async fn serve(
    stream: UnixStream,
    store: Arc<Store>,
    shim: ObservedShim,
    worker: Worker,
) -> io::Result<()> {
    let generation = worker.generation(&store)?;
    let initial = worker.binding(&store, generation)?;
    let peer = UnixStream::from_std(stream.as_fd().try_clone_to_owned()?.into())?;
    let channel = Arc::new(Channel {
        stream: Arc::new(peer),
        store: Arc::clone(&store),
        shim: Arc::new(shim),
        worker: Arc::new(worker),
        generation,
        initial: initial.clone(),
        claude: Default::default(),
    });
    serve_provider(stream, store.mac_store(), initial, channel).await
}

impl Peer for Channel {
    async fn check(&self) -> io::Result<()> {
        let (stream, store, shim, worker) = (
            Arc::clone(&self.stream),
            Arc::clone(&self.store),
            Arc::clone(&self.shim),
            Arc::clone(&self.worker),
        );
        let (generation, initial) = (self.generation, self.initial.clone());
        tokio::task::spawn_blocking(move || {
            worker.check(&stream, &shim)?;
            (worker.binding(&store, generation)? == initial)
                .then_some(())
                .ok_or_else(|| io::Error::other("Mac workspace grant changed"))
        })
        .await
        .map_err(io::Error::other)?
    }

    fn conversation(&self, thread: Option<Uuid>) -> Option<Conversation> {
        let p = self.worker.process;
        match (self.worker.provider, thread) {
            (Provider::ClaudeMac, None) => {
                let reported = crate::desktop_providers::claude::macos::ProofRelay::code_session(
                    p,
                    &self.worker.cwd.path,
                )?;
                (*self.claude.get_or_init(|| reported) == reported)
                    .then_some(Conversation::worker(self.generation))
            }
            (Provider::CodexMac, Some(_)) | (Provider::GeminiMac, None) => Conversation::held(
                &self.worker.home,
                p.pid,
                p.uid,
                thread,
                &self.worker.cwd.path,
            ),
            _ => None,
        }
    }

    fn source(&self, binding: &BrokerBinding) -> io::Result<Option<Arc<dyn SourceCapture>>> {
        let path = self
            .worker
            .cwd
            .path
            .to_str()
            .ok_or_else(|| io::Error::other("invalid workspace path"))?;
        local_workspace(
            path,
            binding,
            self.stream.peer_cred()?,
            Arc::new(Notify::new()),
        )
    }
}
