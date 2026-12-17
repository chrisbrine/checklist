//! Stored machine state of one issuer: `<dir>/machine.json` (mode 0600 in a 0700 directory).
//!
//! The issuer provisioning writes the record: origin, installation, optional CA, the
//! machine attestor key, the machine credential and one binding template for each
//! approved workspace. The host is the only user of the credential. It rotates the
//! machine access itself and writes each rotation back before it uses the result.

use crate::config::MAX_WORKSPACES;
use checklist_cli_capture::{MachineProof, SourceSigner};
use checklist_cli_container_relay::{
    Catalogs, DeclaredCatalogs, HintMachine, SessionCache, hint_renewal_window, workspace_bind,
    write_private,
};
use checklist_client::{
    commands::{
        Attestor, BrokerBinding, ContainerWorkspace, FolderPeer, Installation, Machine,
        MachineHost, Server,
    },
    transport::Trust,
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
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
    /// The file holds `credentials`.
    saved: bool,
}

/// The machine state of each issuer under one root, opened at its first use, so a
/// pairing after the host started needs no restart.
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

    /// The state of `issuer`, or `None` while `<root>/<issuer>/machine.json` does not
    /// exist: the issuer is not paired yet. A file that exists must be private and exact.
    pub(crate) fn get(&self, issuer: &str) -> io::Result<Option<Arc<MachineStore>>> {
        let mut open = self
            .open
            .lock()
            .map_err(|_| io::Error::other("machine state lock"))?;
        if let Some(store) = open.get(issuer) {
            return Ok(Some(Arc::clone(store)));
        }
        let store = match MachineStore::open(&self.root.join(issuer)) {
            Ok(store) => Arc::new(store),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        open.insert(issuer.to_owned(), Arc::clone(&store));
        Ok(Some(store))
    }
}

/// The machine state of one issuer, shared by all channels of that issuer.
pub(crate) struct MachineStore {
    dir: PathBuf,
    record: Record,
    /// The file as opened, without `machine_credentials`: a save refuses when it changed.
    pairing: Value,
    rotation: tokio::sync::Mutex<Rotation>,
    /// Signaled before refreshing the issuer's machine credential so hint streams renew cleanly.
    rotating: tokio::sync::watch::Sender<u64>,
    /// The last tool catalog of each workspace, listed before a conversation enrolls.
    pub(crate) catalogs: Catalogs,
    /// Declared tool listings persisted per channel across container host restarts.
    pub(crate) declared: DeclaredCatalogs,
    /// Verified conversation enrollments retained across channel reconnects.
    pub(crate) sessions: Arc<SessionCache>,
}

impl MachineStore {
    /// Read the record. The directory and the file must be private to the host user.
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
        let rotation = Rotation {
            credentials: record.machine_credentials.clone(),
            at: None,
            saved: true,
        };
        // SAFETY: geteuid takes no arguments and has no error case.
        let owner = unsafe { libc::geteuid() };
        Ok(Self {
            dir: dir.to_owned(),
            record,
            pairing,
            rotation: tokio::sync::Mutex::new(rotation),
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
        recipient: &Self,
        request: &ContainerWorkspace,
    ) -> Option<FolderPeer> {
        let record = &self.record;
        let recipient = &recipient.record;
        if record.origin != recipient.origin || record.installation != recipient.installation {
            return None;
        }
        workspace_bind::signed_peer(
            request,
            record.installation,
            (issuer, &record.machine_credentials, &record.attestor_pkcs8),
            &recipient.machine_credentials,
        )
    }

    /// Use the current issuer credential. If rotation is in flight, refuse the proof.
    pub(crate) fn source_signer(&self) -> io::Result<SourceSigner> {
        let rotation = self
            .rotation
            .try_lock()
            .map_err(|_| io::Error::other("SOURCE_SIGNER_ROTATING"))?;
        let credentials = &rotation.credentials;
        let missing = || io::Error::other("SOURCE_SIGNER_CREDENTIALS_MISSING");
        SourceSigner::new(
            MachineProof {
                origin: &self.record.origin,
                installation: self.record.installation,
                machine_id: credentials["issuer_id"].as_str().ok_or_else(missing)?,
                machine_generation: credentials["issuer_generation"]
                    .as_str()
                    .ok_or_else(missing)?,
            },
            &self.record.attestor_pkcs8,
        )
    }

    /// A machine with the current credential. Rotate first when the last rotation is old.
    pub(crate) async fn machine(&self) -> io::Result<Machine> { Ok(self.load_machine(Duration::ZERO).await?.0) }

    /// A machine for the hint stream with its renewal window and rotation watch.
    pub(crate) async fn hint_machine(&self) -> io::Result<HintMachine> {
        let (machine, renew_after, rotated) = self.load_machine(HINT_RENEW_LEAD).await?;
        Ok(HintMachine { machine, renew_after, rotated })
    }

    async fn load_machine(
        &self, hint_lead: Duration,
    ) -> io::Result<(Machine, Duration, tokio::sync::watch::Receiver<u64>)> {
        let mut rotation = self.rotation.lock().await;
        let window = |c: &Value| hint_renewal_window(c["expires_in"].as_u64(), ROTATE_AFTER, hint_lead, HINT_ROTATE_MARGIN);
        let (renew_at, rotate_at) = window(&rotation.credentials);
        if let Some(at) = rotation.at && at.elapsed() < rotate_at {
            self.write_back(&mut rotation);
            let machine = self.resume(rotation.credentials.clone())?;
            return Ok((machine, renew_at.saturating_sub(at.elapsed()), self.rotating.subscribe()));
        }
        self.rotating.send_modify(|n| *n = n.wrapping_add(1));
        let mut machine = self.resume(rotation.credentials.clone())?;
        machine.refresh().await.map_err(io::Error::other)?;
        *rotation = Rotation { credentials: machine.machine_enrollment().map_err(io::Error::other)?, at: Some(Instant::now()), saved: false };
        self.write_back(&mut rotation);
        Ok((machine, window(&rotation.credentials).0, self.rotating.subscribe()))
    }

    /// Write a rotated credential that the file does not hold yet. A failed write keeps
    /// it in memory and tries again at the next call.
    fn write_back(&self, rotation: &mut Rotation) {
        if rotation.saved {
            return;
        }
        match self.save(&rotation.credentials) {
            Ok(()) => rotation.saved = true,
            Err(error) => eprintln!("checklist-container-host: machine state not saved: {error}"),
        }
    }

    /// The approved binding of `workspace` for this conversation, or `None`.
    pub(crate) fn binding(
        &self,
        workspace: &str,
        scope: &str,
        conversation: Uuid,
        subagent: Option<&str>,
        parent_session: Option<&str>,
    ) -> Option<BrokerBinding> {
        let template = self
            .record
            .workspaces
            .iter()
            .find(|entry| entry.path == workspace)?;
        let mut binding = template.binding.clone();
        if subagent.is_some() != parent_session.is_some()
            || binding.binding_scope != scope
            || binding.subagent.is_some()
            || binding.parent_session.is_some()
        {
            return None;
        }
        binding.conversation = conversation.hyphenated().to_string();
        binding.subagent = subagent.map(str::to_owned);
        binding.parent_session = parent_session.map(str::to_owned);
        binding.validate().is_ok().then_some(binding)
    }

    fn resume(&self, credentials: Value) -> io::Result<Machine> {
        let record = &self.record;
        let trust = record
            .ca_pem
            .as_deref()
            .map_or(Trust::Platform, |pem| Trust::PemRoots(pem.as_bytes()));
        let server = Server::new(&record.origin, trust).map_err(io::Error::other)?;
        let key = Attestor::from_pkcs8(&record.attestor_pkcs8).map_err(io::Error::other)?;
        let mut machine = Machine::resume(
            server,
            &record.origin,
            record.installation,
            key,
            credentials,
        )
        .map_err(io::Error::other)?;
        machine
            .set_host(record.host.as_ref())
            .map_err(io::Error::other)?;
        Ok(machine)
    }

    /// Replace only the credential in the file, atomically.
    fn save(&self, credentials: &Value) -> io::Result<()> {
        let path = self.dir.join(FILE);
        let mut raw: Value = serde_json::from_slice(&fs::read(&path)?).map_err(invalid)?;
        if pairing(raw.clone()) != self.pairing {
            // A new pairing replaced the file: never write the old pairing's credential.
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
    let metadata = fs::symlink_metadata(path)?;
    // SAFETY: geteuid takes no arguments and has no error case.
    let owner = unsafe { libc::geteuid() };
    if metadata.file_type().is_symlink()
        || metadata.uid() != owner
        || metadata.mode() & 0o7777 != mode
    {
        return Err(invalid("machine state is not private"));
    }
    Ok(())
}

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("invalid machine state: {error}"),
    )
}
