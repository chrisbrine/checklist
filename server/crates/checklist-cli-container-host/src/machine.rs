//! Provisioned issuer state in `<dir>/machine.json` (0600 in a 0700 directory).
use crate::config::MAX_WORKSPACES;
use checklist_cli_capture::{MachineProof, SourceSigner};
use checklist_cli_container_relay::{
    Catalogs, DeclaredCatalogs, HintMachine, SessionCache, hint_renewal_window, workspace_bind,
    write_private,
};
use checklist_cli_native_proof::mount_path::cached_slot;
use checklist_client::commands::{
    Attestor, BrokerBinding, ContainerWorkspace, FolderPeer, Installation, Machine, MachineHost,
    Server,
};
use checklist_client::transport::Trust;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

const FILE: &str = "machine.json";
const ROTATE_AFTER: Duration = Duration::from_secs(240);
const HINT_RENEW_LEAD: Duration = Duration::from_secs(30);
const HINT_ROTATE_MARGIN: Duration = Duration::from_secs(10);

#[cfg(test)]
pub(crate) mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    origin: String,
    installation: Installation,
    ca_pem: Option<String>,
    attestor_pkcs8: Vec<u8>,
    host: Option<MachineHost>,
    machine_credentials: Value,
    workspaces: Vec<Workspace>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Workspace {
    path: String,
    binding: BrokerBinding,
}
struct Rotation {
    credentials: Value,
    at: Option<Instant>,
    saved: bool,
}
pub(crate) struct Issuers {
    root: PathBuf,
    open: Mutex<BTreeMap<String, Arc<MachineStore>>>,
}
impl Issuers {
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            open: Mutex::default(),
        }
    }
    pub(crate) fn get(&self, issuer: &str) -> io::Result<Option<Arc<MachineStore>>> {
        let mut open = self
            .open
            .lock()
            .map_err(|_| io::Error::other("machine state lock"))?;
        if let Some(store) = open.get(issuer) {
            return Ok(Some(Arc::clone(store)));
        }
        let store = match MachineStore::open(&self.root.join(issuer)) {
            Ok(s) => Arc::new(s),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        open.insert(issuer.to_owned(), Arc::clone(&store));
        Ok(Some(store))
    }
}
pub(crate) struct MachineStore {
    dir: PathBuf,
    record: Record,
    pairing: Value,
    server: Mutex<Option<Server>>,
    attestor: Mutex<Option<Attestor>>,
    rotation: tokio::sync::Mutex<Rotation>,
    rotating: tokio::sync::watch::Sender<u64>,
    pub(crate) catalogs: Catalogs,
    pub(crate) declared: DeclaredCatalogs,
    pub(crate) sessions: Arc<SessionCache>,
}
impl MachineStore {
    pub(crate) fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join(FILE);
        private(dir, 0o700)?;
        private(&path, 0o600)?;
        let bytes = fs::read(&path)?;
        let record: Record = serde_json::from_slice(&bytes).map_err(invalid)?;
        let pairing = pairing(serde_json::from_slice(&bytes).map_err(invalid)?);
        if !(1..=MAX_WORKSPACES).contains(&record.workspaces.len()) {
            return Err(invalid("workspace count"));
        }
        let credentials = record.machine_credentials.clone();
        // SAFETY: geteuid takes no arguments and has no error case.
        let owner = unsafe { libc::geteuid() };
        Ok(Self {
            dir: dir.to_owned(),
            record,
            pairing,
            server: Mutex::default(),
            attestor: Mutex::default(),
            rotation: tokio::sync::Mutex::new(Rotation {
                credentials,
                at: None,
                saved: true,
            }),
            rotating: tokio::sync::watch::channel(0).0,
            catalogs: Catalogs::open(dir, owner),
            declared: DeclaredCatalogs::open(dir, owner),
            sessions: Arc::new(SessionCache::default()),
        })
    }
    pub(crate) fn origin(&self) -> &str {
        &self.record.origin
    }
    pub(crate) fn folder_peer(
        &self,
        issuer: &str,
        to: &Self,
        req: &ContainerWorkspace,
    ) -> Option<FolderPeer> {
        let (r, rec) = (&self.record, &to.record);
        if r.origin != rec.origin || r.installation != rec.installation {
            return None;
        }
        let from = (issuer, &r.machine_credentials, r.attestor_pkcs8.as_slice());
        workspace_bind::signed_peer(req, r.installation, from, &rec.machine_credentials)
    }
    pub(crate) fn source_signer(&self) -> io::Result<SourceSigner> {
        let rot = self
            .rotation
            .try_lock()
            .map_err(|_| io::Error::other("SOURCE_SIGNER_ROTATING"))?;
        let missing = || io::Error::other("SOURCE_SIGNER_CREDENTIALS_MISSING");
        let proof = MachineProof {
            origin: &self.record.origin,
            installation: self.record.installation,
            machine_id: rot.credentials["issuer_id"].as_str().ok_or_else(missing)?,
            machine_generation: rot.credentials["issuer_generation"]
                .as_str()
                .ok_or_else(missing)?,
        };
        SourceSigner::new(proof, &self.record.attestor_pkcs8)
    }
    pub(crate) async fn machine(&self) -> io::Result<Machine> {
        Ok(self.load_machine(Duration::ZERO).await?.machine)
    }
    pub(crate) async fn hint_machine(&self) -> io::Result<HintMachine> {
        self.load_machine(HINT_RENEW_LEAD).await
    }
    async fn load_machine(&self, lead: Duration) -> io::Result<HintMachine> {
        let mut rot = self.rotation.lock().await;
        let win = |c: &Value| {
            hint_renewal_window(
                c["expires_in"].as_u64(),
                ROTATE_AFTER,
                lead,
                HINT_ROTATE_MARGIN,
            )
        };
        let mk = |machine, renew_after| HintMachine {
            machine,
            renew_after,
            rotated: self.rotating.subscribe(),
        };
        let (renew_at, rotate_at) = win(&rot.credentials);
        if let Some(at) = rot.at
            && at.elapsed() < rotate_at
        {
            self.write_back(&mut rot);
            return Ok(mk(
                self.resume(rot.credentials.clone())?,
                renew_at.saturating_sub(at.elapsed()),
            ));
        }
        self.rotating.send_modify(|n| *n = n.wrapping_add(1));
        let mut machine = self.resume(rot.credentials.clone())?;
        machine.refresh().await.map_err(io::Error::other)?;
        let credentials = machine.machine_enrollment().map_err(io::Error::other)?;
        *rot = Rotation {
            credentials,
            at: Some(Instant::now()),
            saved: false,
        };
        self.write_back(&mut rot);
        Ok(mk(machine, win(&rot.credentials).0))
    }
    fn write_back(&self, rot: &mut Rotation) {
        if rot.saved {
            return;
        }
        match self.save(&rot.credentials) {
            Ok(()) => rot.saved = true,
            Err(e) => eprintln!("checklist-container-host: machine state not saved: {e}"),
        }
    }
    pub(crate) fn binding(
        &self,
        workspace: &str,
        scope: &str,
        conversation: Uuid,
        subagent: Option<&str>,
        parent: Option<&str>,
    ) -> Option<BrokerBinding> {
        let mut b = self
            .record
            .workspaces
            .iter()
            .find(|e| e.path == workspace)?
            .binding
            .clone();
        let bad = subagent.is_some() != parent.is_some()
            || b.binding_scope != scope
            || b.subagent.is_some()
            || b.parent_session.is_some();
        if bad {
            return None;
        }
        b.conversation = conversation.hyphenated().to_string();
        b.subagent = subagent.map(str::to_owned);
        b.parent_session = parent.map(str::to_owned);
        b.validate().is_ok().then_some(b)
    }
    fn shared_server(&self) -> io::Result<Server> {
        cached_slot(&self.server, || {
            let ca = self.record.ca_pem.as_deref();
            let trust = ca.map_or(Trust::Platform, |p| Trust::PemRoots(p.as_bytes()));
            Server::new(&self.record.origin, trust).map_err(io::Error::other)
        })
    }
    fn shared_attestor(&self) -> io::Result<Attestor> {
        let pkcs8 = &self.record.attestor_pkcs8;
        cached_slot(&self.attestor, || {
            Attestor::from_pkcs8(pkcs8).map_err(io::Error::other)
        })
    }
    fn resume(&self, creds: Value) -> io::Result<Machine> {
        let r = &self.record;
        let (srv, key) = (self.shared_server()?, self.shared_attestor()?);
        let mut m = Machine::resume(srv, &r.origin, r.installation, key, creds)
            .map_err(io::Error::other)?;
        m.set_host(r.host.as_ref()).map_err(io::Error::other)?;
        Ok(m)
    }
    fn save(&self, credentials: &Value) -> io::Result<()> {
        let mut raw: Value =
            serde_json::from_slice(&fs::read(self.dir.join(FILE))?).map_err(invalid)?;
        if pairing(raw.clone()) != self.pairing {
            return Err(io::Error::other(
                "machine.json was paired again; restart the host to read it",
            ));
        }
        raw["machine_credentials"] = credentials.clone();
        write_private(&self.dir, FILE, &serde_json::to_vec(&raw).map_err(invalid)?)
    }
}
fn pairing(mut raw: Value) -> Value {
    if let Some(fields) = raw.as_object_mut() {
        fields.remove("machine_credentials");
    }
    raw
}
pub(crate) fn private(path: &Path, mode: u32) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    // SAFETY: geteuid takes no arguments and has no error case.
    let owner = unsafe { libc::geteuid() };
    if m.file_type().is_symlink() || m.uid() != owner || m.mode() & 0o7777 != mode {
        return Err(invalid("machine state is not private"));
    }
    Ok(())
}
fn invalid(e: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("invalid machine state: {e}"),
    )
}
