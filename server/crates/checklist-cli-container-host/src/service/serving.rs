//! MCP serving on an admitted channel.
//!
//! The shim front end runs on the provider's own stdio; the container broker runs on
//! the other end of a socket pair. An issuer without stored machine state stays in
//! diagnostics mode.

use super::{Channel, diagnostics};
use crate::{
    Refusal,
    admission::ProviderKind,
    broker::{self, Host},
    contained, conversation,
    machine::{Issuers, MachineStore},
    procfs::Process,
    staging::Stager,
};
use checklist_cli_host::shim::{self, container::run_on};
use checklist_client::commands::{
    Machine,
    mcp::{
        channel::{BrokerIo, BrokerReply, SharedEnrollment, SourceCapture},
        host_thread,
    },
};
use serde_json::Value;
use std::{io, path::Path, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncWrite, BufReader},
    net::UnixStream,
    time::Instant,
};
use uuid::Uuid;

/// The directory that holds one machine state directory for each issuer.
pub const STATE_ROOT: &str = "/var/lib/checklist-container-host";
const SETTLE: Duration = Duration::from_secs(3);

/// The machine state of each provisioned issuer.
pub struct Stores(Issuers);

impl Stores {
    /// Check `<root>/<issuer>/machine.json` of each issuer. An issuer without that file
    /// stays in diagnostics mode until its pairing writes it; no restart is needed. A
    /// file that is not private or does not parse is logged; the other issuers serve,
    /// and that issuer's connections refuse until the file is right.
    pub fn open<'a>(root: &Path, issuers: impl Iterator<Item = &'a str>) -> Self {
        let stores = Issuers::new(root);
        let mut unpaired = Vec::new();
        for issuer in issuers {
            match stores.get(issuer) {
                Ok(store) => unpaired.extend(store.is_none().then_some(issuer)),
                Err(error) => eprintln!("checklist-container-host: issuer {issuer}: {error}"),
            }
        }
        if !unpaired.is_empty() {
            let names = unpaired.join(", ");
            eprintln!("checklist-container-host: issuers not paired yet: {names}");
        }
        Self(stores)
    }

    /// Serve MCP on the channel until the provider or the broker closes it.
    pub fn serve(&self, channel: &Channel) -> Result<(), Refusal> {
        let store = match self.0.get(&channel.issuer) {
            Ok(Some(store)) => store,
            Ok(None) => return diagnostics(channel),
            Err(error) => {
                eprintln!(
                    "checklist-container-host: issuer {}: {error}",
                    channel.issuer
                );
                return Err(Refusal::Unavailable);
            }
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime
            .block_on(serve(channel, &store))
            .map_err(Refusal::from)
    }
}

async fn serve(channel: &Channel, store: &MachineStore) -> io::Result<()> {
    let input = channel.requests.reader()?;
    let output = channel.replies.writer()?;
    let (front, back) = UnixStream::pair()?;
    let shim = shim::Channel::from_container_stream(front, store.origin());
    let front_end = run_on(shim, shim::DEFAULT_TIMEOUT, input, output);
    let (reader, mut writer) = back.into_split();
    let mut reader = BufReader::new(reader);
    let mut host = Sessions { channel, store };
    let back_end = broker::serve(&mut host, store.origin(), &mut reader, &mut writer);
    tokio::select! {
        _front = front_end => _front,
        _back = back_end => _back,
    }
}

struct Sessions<'a> {
    channel: &'a Channel,
    store: &'a MachineStore,
}

impl Host for Sessions<'_> {
    type Session = (Machine, SharedEnrollment);

    fn conversation(&self, request: &Value) -> Result<Uuid, Refusal> {
        let process = Process::new(&self.channel.proc, self.channel.parent.0);
        match self.channel.provider {
            ProviderKind::Claude => claude(&process, request),
            ProviderKind::Codex => codex(&process, request),
        }
    }

    fn recheck(&self) -> Result<(), Refusal> {
        self.channel.recheck()
    }

    fn stored_catalog(&self) -> Vec<Value> {
        self.store.catalogs.get(&self.channel.workspace)
    }

    async fn enroll(
        &mut self,
        conversation: Uuid,
    ) -> io::Result<Option<(Self::Session, Vec<Value>)>> {
        let scope = scope(self.channel.provider);
        let Some(binding) = self
            .store
            .binding(&self.channel.workspace, scope, conversation)
        else {
            return Ok(None);
        };
        let machine = self.store.machine().await?;
        let channel = self.channel;
        let mut verify = async |reenroll| current(channel, reenroll);
        let source = stager(channel);
        let Ok(mut session) =
            SharedEnrollment::enroll(&machine, &binding, &mut verify, source).await
        else {
            return Ok(None);
        };
        let Some(schemas) = session.discover(&mut verify).await else {
            return Ok(None);
        };
        self.store
            .catalogs
            .remember(&self.channel.workspace, &schemas);
        Ok(Some(((machine, session), schemas)))
    }

    async fn exchange(
        &mut self,
        (machine, session): &mut Self::Session,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        request: Value,
        deadline: Instant,
    ) -> io::Result<Option<BrokerReply>> {
        let channel = self.channel;
        let verify = async |reenroll| current(channel, reenroll);
        session
            .exchange(machine, io, verify, request, deadline)
            .await
    }
}

/// The verify step before each server request and dispatch: the channel is unchanged.
fn current(channel: &Channel, reenroll: bool) -> io::Result<Option<Value>> {
    if reenroll {
        return Err(io::Error::other("container conversation must enroll again"));
    }
    channel
        .recheck()
        .map_err(|refusal| io::Error::other(refusal.code()))?;
    Ok(None)
}

/// The file stager for `attachment_add` and `project_icon_import` with a `path`. Without
/// it (the provider ended or runs as root) such a call returns `FILE_ACCESS_REQUIRED`.
fn stager(channel: &Channel) -> Option<Arc<dyn SourceCapture>> {
    let workspace = (channel.workspace.as_str(), channel.workspace_id);
    let stager = Stager::new(channel.proc.clone(), channel.parent, workspace);
    match stager {
        Ok(stager) => Some(Arc::new(stager)),
        Err(error) => {
            eprintln!("checklist-container-host: no file staging: {error}");
            None
        }
    }
}

fn scope(provider: ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Claude => "claude_container",
        ProviderKind::Codex => "codex_container",
    }
}

/// The Claude session whose transcript holds this call's `tool_use` ID.
fn claude(process: &Process, request: &Value) -> Result<Uuid, Refusal> {
    let tool_use = request["params"]["_meta"]["claudecode/toolUseId"]
        .as_str()
        .ok_or(Refusal::NoSessionId)?;
    let config = match process.environment("CLAUDE_CONFIG_DIR")? {
        Some(dir) => dir,
        None => format!("{}/.claude", home(process)?),
    };
    let slug = conversation::claude_slug(&process.cwd()?);
    let projects = format!("{}/projects/{slug}", config.trim_end_matches('/'));
    let dir = contained::open_dir(&process.root(), &projects).map_err(|_| Refusal::NoSessionId)?;
    conversation::claude_session_settled(&contained::descriptor_path(&dir), tool_use, SETTLE)
}

/// The Codex thread whose rollout file the provider holds open.
fn codex(process: &Process, request: &Value) -> Result<Uuid, Refusal> {
    let bytes = serde_json::to_vec(request).map_err(|_| Refusal::NoSessionId)?;
    let thread = host_thread(&bytes).map_err(|_| Refusal::NoSessionId)?;
    let codex_home = match process.environment("CODEX_HOME")? {
        Some(dir) => dir,
        None => format!("{}/.codex", home(process)?),
    };
    conversation::codex_rollout(&process.descriptor_targets()?, &codex_home, thread)
}

fn home(process: &Process) -> Result<String, Refusal> {
    process
        .environment("HOME")?
        .filter(|home| home.starts_with('/'))
        .ok_or(Refusal::NoSessionId)
}
