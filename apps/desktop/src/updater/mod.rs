//! In-app updates. Only the host owns release trust, downloads and installation paths.
mod archive;
mod feed;
#[cfg(target_os = "macos")]
mod mac;
mod manifest;
mod native;
#[cfg(all(test, not(checklist_mac_bundle)))]
mod rehearsal;
mod restart;
mod signature;
mod stage;
mod storage;
#[cfg(test)]
mod tests;
// The signed app build exports only the desktop, Swift and server source trees.
#[cfg(all(test, not(checklist_mac_bundle)))]
mod vectors;

pub use restart::{helper_mode, start};

use crate::state::State;
use anyhow::{Context, Result, ensure};
use checklist_desktop_core::{UpdateAction, UpdateState, UpdateStatus};
use manifest::Release;
use stage::{Installation, Outcome};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use storage::{Store, Transaction};

#[derive(Clone)]
pub struct Updater {
    state: Arc<State>,
    install: Option<Installation>,
    inner: Arc<Mutex<Progress>>,
}

struct Progress {
    status: UpdateStatus,
    available: Option<Release>,
    staged: Option<Transaction>,
    restarting: bool,
    auto: bool,
    failed: Option<String>,
}

impl Progress {
    fn reset(&mut self, state: UpdateState, message: Option<&str>) {
        self.status.available_version = None;
        self.status.state = state;
        self.status.message = message.map(str::to_owned);
        self.available = None;
    }

    fn can_refresh(&self) -> bool {
        !self.restarting
            && self.staged.is_none()
            && matches!(
                self.status.state,
                UpdateState::Idle
                    | UpdateState::UpToDate
                    | UpdateState::Error
                    | UpdateState::Available
            )
    }

    fn complete(&mut self, result: Result<Outcome>) {
        match result {
            Ok(Outcome::Current) => self.reset(UpdateState::UpToDate, None),
            Ok(Outcome::Available(release)) => {
                self.status.available_version = Some(release.version.clone());
                self.status.state = UpdateState::Available;
                self.status.message = (self.failed.as_ref() == Some(&release.digest))
                    .then(|| "The last launch failed. Retry manually.".into());
                self.available = Some(release);
            }
            Ok(Outcome::Staged(tx)) => {
                self.status.state = UpdateState::ReadyToRestart;
                self.staged = Some(*tx);
            }
            Err(_) => self.reset(
                UpdateState::Error,
                Some("No compatible update could be verified."),
            ),
        }
    }
}

impl Updater {
    pub fn new(state: Arc<State>) -> Self {
        let status = UpdateStatus {
            stream: state.config().update_stream(),
            current_version: env!("CARGO_PKG_VERSION").into(),
            available_version: None,
            state: UpdateState::Idle,
            message: None,
        };
        let progress = Progress {
            status,
            available: None,
            staged: None,
            restarting: false,
            auto: false,
            failed: None,
        };
        Self {
            state,
            install: None,
            inner: Arc::new(Mutex::new(progress)),
        }
    }

    pub fn attach(mut self, profile: &Path, bundle: PathBuf, pin: String) -> Result<Self> {
        let store = Store::open(profile)?;
        let ledger = store.ledger()?;
        if ledger.unfinished.is_some() && ledger.pending.is_none() {
            restart::recover_download(&store)?;
        }
        let active = ledger
            .pending
            .as_ref()
            .map(|tx| &tx.release)
            .or_else(|| ledger.current());
        {
            let mut p = self.lock()?;
            if let Some(release) = active {
                p.status.current_version.clone_from(&release.version);
            }
            p.auto = ledger.auto;
            p.failed = ledger.failed;
        }
        self.install = Some(Installation {
            store: store.clone(),
            bundle,
            pin,
            origin: self.state.config().origin().into(),
        });
        let updater = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            // The trial helper holds the ledger lock through the first healthy
            // workspace. Retry after slow launches and transient file locks.
            for _ in 0..15 {
                if native::installed()
                    .and_then(|path| restart::cleanup(&store, &path))
                    .is_ok()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            if store.policy().is_ok() && store.pins().is_ok() {
                loop {
                    let _ = updater.background_check();
                    tokio::time::sleep(Duration::from_secs(4 * 3600)).await;
                }
            }
        });
        Ok(self)
    }

    fn lock(&self) -> Result<MutexGuard<'_, Progress>> {
        self.inner
            .lock()
            .map_err(|_| anyhow::anyhow!("updater unavailable"))
    }

    fn installation(&self) -> Result<&Installation> {
        self.install.as_ref().context("no installation")
    }

    pub fn status(&self) -> Result<UpdateStatus> {
        Ok(self.lock()?.status.clone())
    }

    pub fn restarting(&self) -> bool {
        self.lock().is_ok_and(|p| p.restarting)
    }

    pub fn rendered(&self) -> Result<()> {
        if let Some(install) = &self.install {
            restart::rendered(&install.store)?;
        }
        Ok(())
    }

    pub fn idle_setting(&self, setting: Option<bool>) -> Result<bool> {
        let mut p = self.lock()?;
        if let Some(value) = setting {
            let store = &self.installation()?.store;
            let _lock = store.0.lock()?;
            let mut ledger = store.ledger()?;
            ensure!(ledger.pending.is_none(), "update pending");
            ledger.auto = value;
            store.save(&ledger)?;
            p.auto = value;
        }
        Ok(p.auto)
    }

    fn background_check(&self) -> Result<()> {
        let mut p = self.lock()?;
        if p.can_refresh() {
            self.fetch(&mut p, None)?;
        }
        Ok(())
    }

    fn fetch(&self, p: &mut Progress, wanted: Option<Release>) -> Result<()> {
        let install = self.installation()?.clone();
        let stream = p.status.stream;
        p.status.state = if wanted.is_some() {
            UpdateState::Downloading
        } else {
            UpdateState::Checking
        };
        if wanted.is_none() {
            p.status.message = None;
            p.status.available_version = None;
            p.available = None;
        }
        let inner = self.inner.clone();
        tokio::spawn(async move {
            let result = install.fetch(stream, wanted.as_ref()).await;
            if let Ok(mut progress) = inner.lock() {
                progress.complete(result);
            }
        });
        Ok(())
    }

    pub fn action(&self, action: UpdateAction) -> Result<UpdateStatus> {
        let mut p = self.lock()?;
        ensure!(
            !p.restarting
                && !matches!(
                    p.status.state,
                    UpdateState::Checking | UpdateState::Downloading
                ),
            "busy"
        );
        match action {
            UpdateAction::SwitchStream { stream } => {
                if let Some(tx) = &p.staged {
                    self.installation()?.discard(tx)?;
                    p.staged = None;
                }
                self.state
                    .update(|config| Ok(config.with_update_stream(stream)))?;
                p.status.stream = stream;
                p.reset(UpdateState::Idle, None);
            }
            UpdateAction::Check => {
                ensure!(p.staged.is_none(), "restart pending");
                self.fetch(&mut p, None)?;
            }
            UpdateAction::Apply => {
                self.apply(&mut p)?;
            }
        }
        Ok(p.status.clone())
    }

    fn apply(&self, p: &mut Progress) -> Result<()> {
        if let Some(tx) = &p.staged {
            if let Err(error) = restart::begin(&self.installation()?.store, tx.clone()) {
                p.staged = None;
                p.reset(
                    UpdateState::Error,
                    Some("Restart failed. Check for updates again."),
                );
                let _ = restart::recover_download(&self.installation()?.store);
                return Err(error);
            }
            p.restarting = true;
        } else {
            let wanted = p.available.clone().context("check for updates first")?;
            self.fetch(p, Some(wanted))?;
        }
        Ok(())
    }
}
