use super::{
    manifest::Release,
    signature::{Pins, canonical},
};
use crate::platform::private::Directory;
use anyhow::{Context, Result, ensure};
use checklist_desktop_core::UpdateStream;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub origin: String,
    pub server_schema: String,
    pub installed: Option<Release>,
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ledger {
    testing: Option<Release>,
    nightly: Option<Release>,
    pub active: Option<UpdateStream>,
    pub web: Option<Web>,
    pub pending: Option<Transaction>,
    pub retire: Vec<Retirement>,
    pub failed: Option<String>,
    pub auto: bool,
    #[serde(default)]
    pub unfinished: Option<Retirement>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Web {
    pub id: Uuid,
    pub pin: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Retirement {
    #[cfg(target_os = "macos")]
    #[serde(default)]
    pub targets: Option<super::mac::Retired>,
    pub work: PathBuf,
    pub web: Option<Uuid>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transaction {
    pub id: Uuid,
    pub installed: PathBuf,
    pub original: String,
    #[cfg(target_os = "macos")]
    pub original_inode: u64,
    #[cfg(target_os = "macos")]
    #[serde(default)]
    pub targets: Option<super::mac::Targets>,
    pub candidate: String,
    pub release: Release,
    pub web: Option<Web>,
    pub bundle: PathBuf,
    pub pin: String,
    pub valid_until: i64,
}

impl Transaction {
    pub fn retirement(&self, success: bool) -> Retirement {
        Retirement {
            work: self.work(),
            web: (!success && !cfg!(target_os = "macos")).then_some(self.id),
            #[cfg(target_os = "macos")]
            targets: self.targets.map(|targets| targets.retiring(success)),
        }
    }

    pub fn work(&self) -> PathBuf {
        self.installed
            .with_file_name(format!(".checklist-update-{}", self.id))
    }

    pub fn helper(&self) -> PathBuf {
        self.work()
            .join(format!("restart{}", std::env::consts::EXE_SUFFIX))
    }

    pub fn staged(&self) -> PathBuf {
        self.work().join(if cfg!(target_os = "macos") {
            "Checklist.app"
        } else {
            "candidate"
        })
    }
}

impl Ledger {
    pub fn floor(&self, stream: UpdateStream) -> Option<&Release> {
        match stream {
            UpdateStream::Testing => self.testing.as_ref(),
            UpdateStream::Nightly => self.nightly.as_ref(),
        }
    }

    pub fn current(&self) -> Option<&Release> {
        self.active.and_then(|s| self.floor(s))
    }

    pub fn accept(&self, release: &Release) -> Result<bool> {
        if self.current() == Some(release) {
            return Ok(false);
        }
        release.advances(self.floor(release.stream))?;
        Ok(true)
    }

    pub fn install(&mut self, release: Release) {
        self.active = Some(release.stream);
        match release.stream {
            UpdateStream::Testing => self.testing = Some(release),
            UpdateStream::Nightly => self.nightly = Some(release),
        }
    }

    pub fn finish(&mut self, success: bool) -> Result<()> {
        let tx = self.pending.take().context("no pending update")?;
        let mut retirement = tx.retirement(success);
        let web = if success {
            self.install(tx.release);
            self.failed = None;
            std::mem::replace(&mut self.web, tx.web)
        } else {
            self.failed = Some(tx.release.digest);
            tx.web
        };
        retirement.web = web.map(|w| w.id);
        self.retire.push(retirement);
        Ok(())
    }
}

#[derive(Clone)]
pub struct Store(pub Arc<Directory>);

impl Store {
    // Register scratch before the first write so a killed download can be retired
    // on the next launch, even if it never reached the ready-to-restart state.
    pub fn track(&self, tx: &Transaction) -> Result<()> {
        let _lock = self.0.lock()?;
        let mut ledger = self.ledger()?;
        ensure!(
            ledger.pending.is_none() && ledger.unfinished.is_none(),
            "update busy"
        );
        ledger.unfinished = Some(tx.retirement(false));
        self.save(&ledger)
    }

    pub fn untrack(&self, tx: &Transaction) -> Result<()> {
        let _lock = self.0.lock()?;
        let mut ledger = self.ledger()?;
        ensure!(
            ledger
                .unfinished
                .take()
                .is_some_and(|item| item.work == tx.work()),
            "wrong staging area"
        );
        self.save(&ledger)
    }
    pub fn open(profile: &Path) -> Result<Self> {
        Ok(Self(Arc::new(Directory::open(profile.join("updates"))?)))
    }

    pub fn policy(&self) -> Result<Policy> {
        let data = self.0.read("policy.json")?.context("no update policy")?;
        Ok(serde_json::from_slice(&data)?)
    }

    pub fn pins(&self) -> Result<Pins> {
        let pins: Pins = canonical(
            &self
                .0
                .read("release-keys.json")?
                .context("no release pins")?,
        )?;
        ensure!(!pins.is_empty(), "empty release pins");
        Ok(pins)
    }

    pub fn ledger(&self) -> Result<Ledger> {
        if let Some(bytes) = self.0.read("ledger.json")? {
            return Ok(serde_json::from_slice(&bytes)?);
        }
        let mut ledger = Ledger::default();
        if self.0.read("policy.json")?.is_some()
            && let Some(initial) = self.policy()?.installed
        {
            ledger.install(initial);
        }
        Ok(ledger)
    }

    pub fn save(&self, ledger: &Ledger) -> Result<()> {
        self.0.write("ledger.json", &serde_json::to_vec(ledger)?)?;
        Ok(())
    }

    pub fn web(&self, id: Uuid) -> PathBuf {
        self.0.path.join(format!("web-{id}"))
    }
}
