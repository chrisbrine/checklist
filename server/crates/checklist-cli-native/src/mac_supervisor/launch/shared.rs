use super::super::provision::Workload;
use super::{BoundWorkspace, Kernel, ObservedShim, Store, mac_channel, pending, spawn, write_mode};
use crate::desktop_providers::codex::{
    SharedCandidate, SharedRequest, SupervisorControl, SupervisorEvent, macos::AppProof,
};
use checklist_cli_host::shim::supervised::SHARED_PROOF;
use checklist_client::commands::{BrokerBinding, mcp::channel::write_frame};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::UnixStream,
    time::{Instant, timeout},
};
use uuid::Uuid;

pub(super) fn identify(shim: &ObservedShim) -> Option<AppProof> {
    let process = &shim.process;
    AppProof::identify(
        process.pid,
        (process.uid, process.gid),
        process.started,
        &shim.audit_token,
    )
}

pub(super) async fn serve(
    channel: UnixStream,
    store: &Arc<Store>,
    source: &Kernel,
    shim: ObservedShim,
    app: AppProof,
) -> io::Result<()> {
    let supervisor = Supervisor {
        channel,
        source,
        shim,
        app,
        store,
    };
    supervisor.check()?;
    let credentials = store.credentials().await?;
    let action = json!({
        "kind":"serve_shared","channel_fd":supervisor.channel.as_raw_fd(),
        "peer_pid":supervisor.shim.process.pid,"peer_uid":supervisor.shim.process.uid,
        "mac_peer":supervisor.shim.wire()
    });
    let payload = store.provision(credentials, action).await;
    supervisor.check()?;
    let (mut control, _child) = spawn(&supervisor.channel, store.origin())?;
    timeout(Duration::from_secs(5), write_frame(&mut control, &payload)).await??;
    write_mode(&supervisor.channel, SHARED_PROOF, || supervisor.check()).await?;
    supervisor.control(control).await
}

struct Supervisor<'a> {
    channel: UnixStream,
    source: &'a Kernel,
    shim: ObservedShim,
    app: AppProof,
    store: &'a Arc<Store>,
}

struct Thread<'a> {
    thread: Uuid,
    workspace: PathBuf,
    binding: BrokerBinding,
    root: BoundWorkspace,
    attempt: Uuid,
    deadline: Instant,
    queued: bool,
    proof: Option<Workload<'a>>,
    _wake: Option<super::super::wake::Worker>,
}

impl<'a> Supervisor<'a> {
    fn check(&self) -> io::Result<()> {
        if ObservedShim::observe(&self.channel, self.source)? != self.shim || !self.app.current() {
            return Err(refused());
        }
        Ok(())
    }

    async fn control(&self, control: UnixStream) -> io::Result<()> {
        let mut control = SupervisorControl::new(control);
        let mut threads: BTreeMap<_, Thread<'_>> = BTreeMap::new();
        while self.control_step(&mut control, &mut threads).await? {}
        Ok(())
    }

    async fn control_step(
        &self,
        control: &mut SupervisorControl,
        threads: &mut BTreeMap<Uuid, Thread<'a>>,
    ) -> io::Result<bool> {
        let deadline = threads
            .values()
            .filter_map(|entry| entry.proof.as_ref().map(|_| entry.deadline))
            .min();
        match control.receive(deadline).await? {
            SupervisorEvent::Closed => return Ok(false),
            SupervisorEvent::Expiry => {
                threads.retain(|_, entry| entry.proof.is_none() || entry.deadline > Instant::now())
            }
            SupervisorEvent::Request(request) => {
                self.check()?;
                control.reply(self.respond(threads, request).await?).await?;
            }
        }
        Ok(true)
    }

    async fn respond(
        &self,
        threads: &mut BTreeMap<Uuid, Thread<'a>>,
        request: SharedRequest,
    ) -> io::Result<Value> {
        let (thread, attempt) = match request {
            SharedRequest::AwaitControl => return Err(refused()),
            SharedRequest::Candidate { thread, attempt } => {
                return self.candidate(threads, (thread, attempt)).await;
            }
            SharedRequest::Admit {
                thread, attempt, ..
            }
            | SharedRequest::Verify { thread, attempt }
            | SharedRequest::Release { thread, attempt }
            | SharedRequest::Deliver {
                thread, attempt, ..
            } => (thread, attempt),
        };
        let Some(entry) = threads
            .get_mut(&thread)
            .filter(|entry| entry.attempt == attempt)
        else {
            return Ok(current(false));
        };
        if matches!(request, SharedRequest::Release { .. }) {
            threads.remove(&thread);
            return Ok(current(true));
        }
        if let SharedRequest::Deliver {
            sealed_challenge, ..
        } = request
        {
            return Ok(current(self.deliver(entry, &sealed_challenge).await));
        }
        let valid = self.thread_current(entry);
        let SharedRequest::Admit { recipient, .. } = request else {
            return Ok(current(valid));
        };
        let ready = valid
            && entry.queued
            && Instant::now() < entry.deadline
            && entry.proof.take().is_some();
        if let (true, Some(recipient)) = (ready, recipient) {
            entry._wake = super::super::wake::codex(
                self.store.clone(),
                self.app.clone(),
                entry.workspace.clone(),
                entry.binding.clone(),
                recipient,
            );
        }
        Ok(current(ready))
    }

    async fn candidate(
        &self,
        threads: &mut BTreeMap<Uuid, Thread<'a>>,
        (thread, attempt): (Uuid, Uuid),
    ) -> io::Result<Value> {
        if thread.is_nil()
            || attempt.is_nil()
            || threads.len() >= 16
            || threads.contains_key(&thread)
        {
            return Ok(current(false));
        }
        let Ok(proof) = self.store.claim_peer(thread) else {
            return Ok(current(false));
        };
        let app = self.app.clone();
        let workspace = tokio::task::spawn_blocking(move || app.active_workspace(thread))
            .await
            .map_err(io::Error::other)?;
        let Some(workspace) = workspace else {
            return Ok(current(false));
        };
        let credentials = self.store.credentials().await?;
        let Ok((entry, candidate)) = self.pin((thread, attempt), workspace, credentials, proof)
        else {
            return Ok(current(false));
        };
        threads.insert(thread, entry);
        Ok(json!({"candidate":candidate}))
    }

    fn pin(
        &self,
        (thread, attempt): (Uuid, Uuid),
        workspace: PathBuf,
        credentials: Value,
        proof: Workload<'a>,
    ) -> io::Result<(Thread<'a>, SharedCandidate)> {
        let binding = self.grant(thread, &workspace)?;
        let root = BoundWorkspace::from_observed_root(&workspace, &binding)?;
        let metadata = workspace.metadata()?;
        let channel_pin = mac_channel::pin_digest(self.shim.channel_pin, &self.shim.process)?;
        let target = self.app.target(
            thread,
            &binding.native_installation,
            channel_pin,
            attempt,
            (metadata.dev(), metadata.ino()),
        )?;
        binding
            .validate_conversation_proof(&target)
            .map_err(io::Error::other)?;
        let workspace_text = workspace.to_str().ok_or_else(refused)?.to_owned();
        let entry = Thread {
            thread,
            workspace,
            binding: binding.clone(),
            root,
            attempt: target.delivery_attempt,
            deadline: Instant::now() + pending::BUDGET,
            queued: false,
            proof: Some(proof),
            _wake: None,
        };
        self.check()?;
        if !self.thread_current(&entry) {
            return Err(refused());
        }
        Ok((
            entry,
            SharedCandidate {
                binding,
                target,
                workspace: workspace_text,
                machine_credentials: credentials,
            },
        ))
    }

    fn grant(&self, thread: Uuid, workspace: &Path) -> io::Result<BrokerBinding> {
        let process = &self.shim.process;
        self.store
            .codex_grant((process.uid, process.gid), workspace, thread)
    }

    fn thread_current(&self, entry: &Thread<'_>) -> bool {
        self.app.workspace(entry.thread).as_ref() == Some(&entry.workspace)
            && entry.root.verify().is_ok()
            && self
                .grant(entry.thread, &entry.workspace)
                .is_ok_and(|grant| grant == entry.binding)
    }

    async fn deliver(&self, entry: &mut Thread<'_>, sealed: &str) -> bool {
        let thread = entry.thread;
        if entry.proof.is_none()
            || entry.queued
            || !pending::valid_sealed(sealed)
            || Instant::now() >= entry.deadline
        {
            return false;
        }
        entry.queued = true;
        self.app
            .deliver(thread, &entry.workspace, sealed, || {
                Instant::now() < entry.deadline
                    && self.check().is_ok()
                    && self.thread_current(entry)
            })
            .await
            && self.check().is_ok()
    }
}

fn current(is_current: bool) -> Value {
    json!({"current":is_current})
}

fn refused() -> io::Error {
    io::Error::other("unverified Codex app channel")
}
