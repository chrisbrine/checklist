use crate::shim::supervised::{protected_path, reject_extended_acl};
use checklist_client::{
    commands::{Attestor, BrokerBinding, Digest, Installation, Machine, Server},
    transport::Trust,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::Mutex as PeerMutex,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use uuid::Uuid;

mod codex_exec;
mod host;
mod pairing;
pub use codex_exec::CodexExec;
use host::HostIdentity;

pub const DIRECTORY: &str = "/Library/ChecklistMachine";
const MAX_FILE: u64 = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Codex,
    CodexCli,
    Claude,
}

impl Provider {
    fn binding(self) -> (&'static str, &'static str) {
        match self {
            Self::Codex => ("codex", "codex_desktop"),
            Self::CodexCli => ("codex", "codex_cli"),
            Self::Claude => ("claude", "claude_desktop"),
        }
    }
}

#[derive(Clone, Copy)]
pub struct ObservedWorkspace<'a> {
    pub owner: (u32, u32),
    pub provider: Provider,
    pub installation: Uuid,
    pub path: &'a Path,
    pub conversation: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    origin: String,
    installation: Installation,
    ca_pem: Option<String>,
    grants: Vec<Grant>,
    cli_installation: Option<Uuid>,
    project_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    provider: Provider,
    native_installation: Uuid,
    uid: u32,
    gid: u32,
    workspace_path: PathBuf,
    workspace_id: String,
    root_ref: String,
    root_fingerprint: Digest,
    roles: BTreeSet<String>,
    capabilities: BTreeSet<String>,
}

impl Config {
    fn pairing_account(&self) -> io::Result<(u32, u32)> {
        self.grants
            .first()
            .map(|grant| (grant.uid, grant.gid))
            .filter(|&(uid, gid)| uid != 0 && gid != 0)
            .filter(|&account| {
                self.grants
                    .iter()
                    .all(|grant| (grant.uid, grant.gid) == account)
            })
            .ok_or_else(|| io::Error::other("Mac pairing needs one installing account"))
    }

    fn check_origin(&self, origin: &str) -> io::Result<()> {
        if self.origin != origin {
            return Err(io::Error::other(
                "Mac provisioning belongs to a different origin",
            ));
        }
        if self.installation.server_id.is_nil() || self.installation.incarnation.is_nil() {
            return Err(io::Error::other(
                "Mac supervisor needs an approved installation",
            ));
        }
        Ok(())
    }

    fn grant(&self, launch: ObservedWorkspace<'_>) -> io::Result<BrokerBinding> {
        let mut matches = self.grants.iter().filter(|grant| grant.matches(launch));
        let grant = matches
            .next()
            .filter(|_| matches.next().is_none())
            .ok_or_else(|| io::Error::other("Mac launch has no unique workspace grant"))?;
        grant.binding(launch.conversation)
    }

    fn desktop_grant(
        &self,
        owner: (u32, u32),
        provider: Provider,
        workspace: &Path,
    ) -> io::Result<&Grant> {
        let mut matches = self.grants.iter().filter(|grant| {
            (
                grant.provider,
                grant.uid,
                grant.gid,
                grant.workspace_path.as_path(),
            ) == (provider, owner.0, owner.1, workspace)
        });
        matches
            .next()
            .filter(|_| matches.next().is_none())
            .ok_or_else(|| io::Error::other("Mac app has no unique workspace grant"))
    }
}

impl Grant {
    fn binding(&self, conversation: Uuid) -> io::Result<BrokerBinding> {
        let (provider, scope) = self.provider.binding();
        let mut binding = BrokerBinding {
            provider: provider.into(),
            binding_scope: scope.into(),
            native_installation: self.native_installation.to_string(),
            conversation: conversation.to_string(),
            subagent: None,
            parent_session: None,
            workspace_id: self.workspace_id.clone(),
            root_ref: self.root_ref.clone(),
            root_fingerprint: self.root_fingerprint,
            roles: self.roles.clone(),
            capabilities: self.capabilities.clone(),
        };
        binding
            .capabilities
            .remove(checklist_client::commands::CODEX_HANDOFF_REPORT_CAPABILITY);
        binding
            .validate()
            .map_err(|_| io::Error::other("invalid Mac workspace grant"))?;
        Ok(binding)
    }

    fn matches(&self, launch: ObservedWorkspace<'_>) -> bool {
        (self.uid, self.gid) == launch.owner
            && self.provider == launch.provider
            && self.native_installation == launch.installation
            && self.workspace_path == launch.path
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    origin: String,
    expires_at: u64,
    credentials: Option<Value>,
}

impl Saved {
    fn new(origin: &str, machine: &Machine) -> io::Result<Self> {
        let credentials = machine.machine_enrollment().map_err(io::Error::other)?;
        let lifetime = credentials["expires_in"]
            .as_u64()
            .ok_or_else(|| io::Error::other("invalid Mac machine credential lifetime"))?;
        Ok(Self {
            origin: origin.into(),
            expires_at: now()? + lifetime,
            credentials: Some(credentials),
        })
    }
}

pub struct MacStore {
    _lease: File,
    config: Config,
    host: HostIdentity,
    key: Vec<u8>,
    rotation: Mutex<()>,
    peers: PeerMutex<BTreeSet<Uuid>>,
}

impl MacStore {
    pub fn open(origin: &str, initialize: bool) -> io::Result<Self> {
        let lease = lock()?;
        let config: Config = read_json("config.json")?;
        config.check_origin(origin)?;
        Ok(Self {
            _lease: lease,
            config,
            host: HostIdentity::load()?,
            key: key(initialize)?,
            rotation: Mutex::new(()),
            peers: PeerMutex::default(),
        })
    }

    pub fn claim_peer(&self, conversation: Uuid) -> io::Result<Workload<'_>> {
        let mut peers = self
            .peers
            .lock()
            .map_err(|_| io::Error::other("Mac workload ledger unavailable"))?;
        if !peers.insert(conversation) {
            return Err(io::Error::other("Mac conversation already has a broker"));
        }
        Ok(Workload {
            peers: &self.peers,
            conversation,
        })
    }

    pub fn origin(&self) -> &str {
        &self.config.origin
    }

    pub fn fingerprint(&self) -> io::Result<Digest> {
        Ok(self.attestor()?.fingerprint())
    }

    pub fn grant(&self, launch: ObservedWorkspace<'_>) -> io::Result<BrokerBinding> {
        self.current_config()?.grant(launch)
    }

    pub fn desktop_installation(
        &self,
        provider: Provider,
        (uid, gid): (u32, u32),
        workspace: &Path,
    ) -> io::Result<Uuid> {
        Ok(self
            .current_config()?
            .desktop_grant((uid, gid), provider, workspace)?
            .native_installation)
    }

    pub fn codex_grant(
        &self,
        owner: (u32, u32),
        workspace: &Path,
        thread: Uuid,
    ) -> io::Result<BrokerBinding> {
        self.current_config()?
            .desktop_grant(owner, Provider::Codex, workspace)?
            .binding(thread)
    }

    fn current_config(&self) -> io::Result<Config> {
        let current: Config = read_json("config.json")?;
        if current.project_id != self.config.project_id
            || current.origin != self.origin()
            || current.installation != self.config.installation
            || current.ca_pem != self.config.ca_pem
        {
            return Err(io::Error::other("Mac supervisor installation changed"));
        }
        Ok(current)
    }

    pub async fn wake_machine(&self) -> io::Result<Machine> {
        let mut machine = Machine::resume(
            self.server()?,
            self.origin(),
            self.config.installation,
            self.attestor()?,
            self.credentials().await?,
        )
        .map_err(io::Error::other)?;
        self.host.configure(&mut machine).await?;
        Ok(machine)
    }

    pub fn wake_project(&self) -> io::Result<Option<String>> {
        Ok(self.current_config()?.project_id)
    }

    pub async fn credentials(&self) -> io::Result<Value> {
        let _rotation = self.rotation.lock().await;
        let mut saved: Saved = read_json("credentials.json")?;
        let credentials = saved.credentials.take().ok_or_else(|| {
            io::Error::other("Mac machine rotation requires fresh owner approval")
        })?;
        let now = now()?;
        let mut machine = Machine::resume(
            self.server()?,
            &saved.origin,
            self.config.installation,
            self.attestor()?,
            credentials,
        )
        .map_err(io::Error::other)?;
        if saved.expires_at <= now + 60 || saved.expires_at > now + 600 {
            self.host.configure(&mut machine).await?;
            // A canceled or uncertain refresh cannot revive the old chain on disk.
            persist(&saved)?;
            machine.refresh().await.map_err(io::Error::other)?;
            persist(&Saved::new(self.origin(), &machine)?)?;
        }
        machine.machine_enrollment().map_err(io::Error::other)
    }

    pub async fn provision(&self, credentials: Value, action: Value) -> Value {
        let Installation {
            server_id,
            incarnation,
        } = self.config.installation;
        let mut provision = json!({
            "origin": self.origin(),
            "installation": {"server_id":server_id,"incarnation":incarnation},
            "ca_pem":self.config.ca_pem,
            "attestor_pkcs8":self.key,
            "enrollment":{"kind":"resume","credentials":credentials},
            "action":action,
        });
        if let Some(host) = self.host.report().await {
            provision["host"] = json!(host);
        }
        provision
    }

    fn server(&self) -> io::Result<Server> {
        Server::new(self.origin(), self.trust()).map_err(io::Error::other)
    }

    /// A pinned `ca_pem` is the only trusted root; without it the platform roots apply.
    fn trust(&self) -> Trust<'_> {
        self.config
            .ca_pem
            .as_ref()
            .map_or(Trust::Platform, |pem| Trust::PemRoots(pem.as_bytes()))
    }

    fn attestor(&self) -> io::Result<Attestor> {
        Attestor::from_pkcs8(&self.key).map_err(io::Error::other)
    }
}

pub struct Workload<'a> {
    peers: &'a PeerMutex<BTreeSet<Uuid>>,
    conversation: Uuid,
}

impl Drop for Workload<'_> {
    fn drop(&mut self) {
        if let Ok(mut peers) = self.peers.lock() {
            peers.remove(&self.conversation);
        }
    }
}

fn now() -> io::Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .map_err(io::Error::other)
}

fn lock() -> io::Result<File> {
    use std::os::fd::AsRawFd;

    protected_path(Path::new(DIRECTORY), true)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(Path::new(DIRECTORY).join("lease"))?;
    check_file(&lock, 0)?;
    // SAFETY: the live file remains open for the supervisor's lifetime.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::other(
            "Mac supervisor provisioning is already in use",
        ));
    }
    Ok(lock)
}

fn key(initialize: bool) -> io::Result<Vec<u8>> {
    let name = "attestor.pkcs8";
    match read(name) {
        Err(error) if error.kind() == io::ErrorKind::NotFound && initialize => {
            let key = Attestor::generate_key().map_err(io::Error::other)?;
            write_private(name, &key)?;
            Ok(key)
        }
        result => result,
    }
}

fn read_json<T: DeserializeOwned>(name: &str) -> io::Result<T> {
    serde_json::from_slice(&read(name)?)
        .map_err(|_| io::Error::other("invalid Mac provisioning data"))
}

fn read(name: &str) -> io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(Path::new(DIRECTORY).join(name))?;
    check_file(&file, 0)?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(io::Error::other("Mac provisioning file exceeded its limit"));
    }
    Ok(bytes)
}

fn check_file(file: &File, owner: u32) -> io::Result<()> {
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != owner
        || metadata.mode() & 0o077 != 0
        || metadata.nlink() != 1
    {
        return Err(io::Error::other("unprotected Mac supervisor file"));
    }
    reject_extended_acl(file.as_fd())
}

fn persist(saved: &Saved) -> io::Result<()> {
    let bytes = serde_json::to_vec(saved)
        .map_err(|_| io::Error::other("invalid Mac machine credentials"))?;
    write_private("credentials.json", &bytes)
}

fn write_private(name: &str, bytes: &[u8]) -> io::Result<()> {
    let root = Path::new(DIRECTORY);
    let temporary = root.join(format!(".pending-{}", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, root.join(name))?;
        File::open(root)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests;
