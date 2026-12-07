use super::provider::{Provider, VerifiedLaunch};
use checklist_cli_host::shim::supervised::{
    protected_path, reject_extended_acl, signed_socket_peer,
};
use checklist_client::{
    commands::{
        Attestor, BrokerBinding, Digest, Installation, Machine, Server, mcp::channel::read_frame,
        mcp::channel::write_frame,
    },
    transport::Trust,
};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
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
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{io::BufReader, sync::Mutex, time::timeout};
use uuid::Uuid;

mod codex_exec;
pub(super) use codex_exec::CodexExec;

pub(super) const DIRECTORY: &str = "/Library/ChecklistMachine";
const APP: &str = "/Applications/Checklist.app/Contents/MacOS/ChecklistApp";
const MAX_FILE: u64 = 64 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    origin: String,
    installation: Installation,
    ca_pem: Option<String>,
    grants: Vec<Grant>,
    cli_installation: Option<Uuid>,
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

    fn grant(&self, launch: &VerifiedLaunch) -> io::Result<BrokerBinding> {
        let mut matches = self.grants.iter().filter(|grant| grant.matches(launch));
        let grant = matches
            .next()
            .filter(|_| matches.next().is_none())
            .ok_or_else(|| io::Error::other("Mac launch has no unique workspace grant"))?;
        grant.binding(launch.canonical_conversation()?)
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
            .remove(crate::codex_handoff::CAPABILITY);
        binding
            .validate()
            .map_err(|_| io::Error::other("invalid Mac workspace grant"))?;
        Ok(binding)
    }

    fn matches(&self, launch: &VerifiedLaunch) -> bool {
        (self.uid, self.gid) == (launch.process.uid, launch.process.gid)
            && self.provider == launch.provider
            && self.native_installation == launch.installation
            && self.workspace_path == launch.workspace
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

pub(super) struct Store {
    _lease: File,
    config: Config,
    key: Vec<u8>,
    rotation: Mutex<()>,
    peers: PeerMutex<BTreeSet<Uuid>>,
}

impl Store {
    pub(super) fn open(origin: &str, initialize: bool) -> io::Result<Self> {
        let lease = lock()?;
        let config: Config = read_json("config.json")?;
        config.check_origin(origin)?;
        Ok(Self {
            _lease: lease,
            config,
            key: key(initialize)?,
            rotation: Mutex::new(()),
            peers: PeerMutex::default(),
        })
    }

    pub(super) fn claim_peer(&self, conversation: Uuid) -> io::Result<Workload<'_>> {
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

    pub(super) fn origin(&self) -> &str {
        &self.config.origin
    }

    pub(super) fn fingerprint(&self) -> io::Result<Digest> {
        Ok(self.attestor()?.fingerprint())
    }

    pub(super) fn grant(&self, launch: &VerifiedLaunch) -> io::Result<BrokerBinding> {
        self.current_config()?.grant(launch)
    }

    pub(super) fn desktop_installation(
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

    pub(super) fn codex_grant(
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
        if current.origin != self.origin()
            || current.installation != self.config.installation
            || current.ca_pem != self.config.ca_pem
        {
            return Err(io::Error::other("Mac supervisor installation changed"));
        }
        Ok(current)
    }

    pub(super) async fn credentials(&self) -> io::Result<Value> {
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
            // A canceled or uncertain refresh cannot revive the old chain on disk.
            persist(&saved)?;
            machine.refresh().await.map_err(io::Error::other)?;
            persist(&Saved::new(self.origin(), &machine)?)?;
        }
        machine.machine_enrollment().map_err(io::Error::other)
    }

    pub(super) fn provision(&self, credentials: Value, action: Value) -> Value {
        let Installation {
            server_id,
            incarnation,
        } = self.config.installation;
        json!({
            "origin": self.origin(),
            "installation": {"server_id":server_id,"incarnation":incarnation},
            "ca_pem":self.config.ca_pem,
            "attestor_pkcs8":self.key,
            "enrollment":{"kind":"resume","credentials":credentials},
            "action":action,
        })
    }

    pub(super) async fn pair(&self) -> io::Result<()> {
        let (reader, mut writer) = admin()?.into_split();
        let mut reader = BufReader::new(reader);
        let bytes = timeout(Duration::from_secs(5), read_frame(&mut reader, 4096))
            .await??
            .ok_or_else(|| io::Error::other("Mac pairing approval missing"))?;
        let Pair { approval_id, code } = serde_json::from_slice(&bytes)
            .map_err(|_| io::Error::other("invalid Mac pairing approval"))?;
        let machine = Machine::pair(
            self.server()?,
            self.config.installation,
            self.attestor()?,
            &approval_id.to_string(),
            &code,
        )
        .await
        .map_err(io::Error::other)?;
        persist(&Saved::new(self.origin(), &machine)?)?;
        write_frame(&mut writer, &json!({"paired":true})).await
    }

    fn server(&self) -> io::Result<Server> {
        let trust = self
            .config
            .ca_pem
            .as_ref()
            .map_or(Trust::Platform, |pem| Trust::PemRoots(pem.as_bytes()));
        Server::new(self.origin(), trust).map_err(io::Error::other)
    }

    fn attestor(&self) -> io::Result<Attestor> {
        Attestor::from_pkcs8(&self.key).map_err(io::Error::other)
    }
}

pub(super) struct Workload<'a> {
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    approval_id: Uuid,
    code: String,
}

fn admin() -> io::Result<tokio::net::UnixStream> {
    use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
    // SAFETY: this copies stdin into a dedicated and close-on-exec fd.
    let fd = unsafe { libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 3) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fcntl returned a new owned fd.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let socket = checklist_cli_host::inherited_stream(fd.into_raw_fd())?;
    signed_socket_peer(&socket, Path::new(APP))?;
    Ok(socket)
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
            let key = EcdsaKeyPair::generate_pkcs8(
                &ECDSA_P256_SHA256_FIXED_SIGNING,
                &SystemRandom::new(),
            )
            .map_err(|_| io::Error::other("Mac attestor generation failed"))?;
            write_private(name, key.as_ref())?;
            Ok(key.as_ref().to_vec())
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
