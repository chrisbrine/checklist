mod worker;

use super::{Kernel, ObservedShim, Store};
use crate::machine_host::mac_channel::local_workspace;
use checklist_cli_host::mac_machine::Provider;
use checklist_cli_host::mac_machine::broker::{Peer, serve_provider};
use checklist_cli_native_proof::macos::conversation::Conversation;
use checklist_client::commands::{BrokerBinding, mcp::channel::SourceCapture};
use std::{io, os::fd::AsFd, sync::Arc};
use tokio::{net::UnixStream, sync::Notify};
use uuid::Uuid;
pub(super) use worker::Worker;

struct Channel<'a> {
    stream: &'a UnixStream,
    store: &'a Store,
    shim: ObservedShim,
    worker: Worker,
    generation: Uuid,
    initial: BrokerBinding,
    claude: std::sync::OnceLock<Uuid>,
}

pub(super) async fn serve(
    stream: UnixStream,
    store: &Store,
    shim: ObservedShim,
    worker: Worker,
) -> io::Result<()> {
    let generation = worker.generation(store)?;
    let initial = worker.binding(store, generation)?;
    let peer = UnixStream::from_std(stream.as_fd().try_clone_to_owned()?.into())?;
    let channel = Channel {
        stream: &peer,
        store,
        shim,
        worker,
        generation,
        initial: initial.clone(),
        claude: Default::default(),
    };
    serve_provider(stream, store, initial, &channel).await
}

impl Peer for Channel<'_> {
    fn check(&self) -> io::Result<()> {
        self.worker.check(self.stream, &self.shim)?;
        if self.worker.binding(self.store, self.generation)? != self.initial {
            return Err(io::Error::other("Mac workspace grant changed"));
        }
        Ok(())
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
