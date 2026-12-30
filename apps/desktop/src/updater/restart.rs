use super::{
    archive, native,
    storage::{Ledger, Store, Transaction},
};
use crate::platform::private::Directory;
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::File,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};
use uuid::Uuid;

const HELPER: &str = "--checklist-restart-helper";
const RECOVER: &str = "--checklist-recover-update";
const TRIAL: &str = "CHECKLIST_DESKTOP_TRIAL";
#[cfg(not(test))]
const TRIAL_TIMEOUT: Duration = Duration::from_secs(60);
#[cfg(test)]
const TRIAL_TIMEOUT: Duration = Duration::from_secs(5);
const STEP: Duration = Duration::from_millis(100);

fn profile() -> Result<PathBuf> {
    let path = crate::state::profile(false)?;
    #[cfg(checklist_mac_bundle)]
    let path = path.join("org.checklist.app");
    Ok(path)
}

pub fn helper_mode() -> Result<bool> {
    let Some(mode) = std::env::args_os().nth(1) else {
        return Ok(false);
    };
    if mode != HELPER && mode != RECOVER {
        return Ok(false);
    }
    drop(run_helper(&profile()?, mode == RECOVER, command)?);
    Ok(true)
}

type Launcher = fn(&Transaction, bool) -> Command;

pub(super) fn run_helper(profile: &Path, recover: bool, launch: Launcher) -> Result<Child> {
    let store = Store::open(profile)?;
    let _exclusive = wait_for_exit(&store.0.path)?;
    let mut ledger = store.ledger()?;
    let tx = ledger.pending.clone().context("no pending update")?;
    verify_helper(&tx)?;
    let lock = wait_for_exit(profile)?;
    if recover {
        drop(lock);
        rollback(&store, &mut ledger, &tx, launch)
    } else {
        activate(&store, &mut ledger, &tx, lock, launch)
    }
}

fn wait_for_exit(profile: &Path) -> Result<File> {
    let dir = Directory::open(profile.to_owned())?;
    let until = Instant::now() + Duration::from_secs(45);
    loop {
        if let Ok(file) = dir.lock() {
            return Ok(file);
        }
        ensure!(Instant::now() < until, "previous app is still running");
        sleep(STEP);
    }
}

fn launch_helper(tx: &Transaction, mode: &str) -> Result<()> {
    ensure!(
        native::digest(&tx.helper())? == tx.original,
        "helper changed"
    );
    Command::new(tx.helper())
        .arg(mode)
        .env_remove(TRIAL)
        .stdin(Stdio::null())
        .spawn()?;
    Ok(())
}

pub fn begin(store: &Store, tx: Transaction) -> Result<()> {
    let _lock = store.0.lock()?;
    let mut ledger = persist(store, &tx)?;
    if let Err(error) = launch_helper(&tx, HELPER) {
        ledger.finish(false)?;
        store.save(&ledger)?;
        return Err(error);
    }
    Ok(())
}

pub(super) fn persist(store: &Store, tx: &Transaction) -> Result<Ledger> {
    let mut ledger = store.ledger()?;
    ensure!(
        ledger.pending.is_none() && ledger.accept(&tx.release)?,
        "stale update"
    );
    ensure!(
        time::OffsetDateTime::now_utc().unix_timestamp() < tx.valid_until,
        "staged release expired"
    );
    ensure!(
        ledger
            .unfinished
            .take()
            .is_some_and(|work| work.work == tx.work()),
        "wrong staging area"
    );
    ledger.pending = Some(tx.clone());
    store.save(&ledger)?;
    Ok(ledger)
}

fn command(tx: &Transaction, _: bool) -> Command {
    let mut cmd = Command::new(archive::program(&tx.installed));
    if !cfg!(target_os = "macos") {
        cmd.arg("--bundle")
            .arg(&tx.bundle)
            .arg("--bundle-sha256")
            .arg(&tx.pin);
    }
    cmd.env_remove(TRIAL).stdin(Stdio::null());
    cmd
}

pub(super) fn activate(
    store: &Store,
    ledger: &mut Ledger,
    tx: &Transaction,
    lock: File,
    launch: Launcher,
) -> Result<Child> {
    let switched = native::swap(tx, true);
    drop(lock);
    if switched.is_ok() {
        let child = launch(tx, true).env(TRIAL, tx.id.to_string()).spawn();
        if let Ok(mut child) = child {
            if healthy(store, &mut child, tx.id, TRIAL_TIMEOUT).unwrap_or(false) {
                ledger.finish(true)?;
                store.save(ledger)?;
                return Ok(child);
            }
            if child.try_wait()?.is_none() {
                child.kill()?;
            }
            child.wait()?;
        }
    }
    rollback(store, ledger, tx, launch)
}

pub fn healthy(store: &Store, child: &mut Child, id: Uuid, timeout: Duration) -> Result<bool> {
    let until = Instant::now() + timeout;
    while Instant::now() < until && child.try_wait()?.is_none() {
        if store.0.read("healthy")?.as_deref() == Some(id.as_bytes()) {
            sleep(Duration::from_millis(750));
            return Ok(child.try_wait()?.is_none());
        }
        sleep(STEP);
    }
    Ok(false)
}

fn rollback(
    store: &Store,
    ledger: &mut Ledger,
    tx: &Transaction,
    launch: Launcher,
) -> Result<Child> {
    let active = native::verify(&tx.installed)?;
    if active != tx.original || native::exchanged(tx)? {
        ensure!(active == tx.candidate, "unexpected installed image");
        native::swap(tx, false)?;
    }
    ledger.finish(false)?;
    store.save(ledger)?;
    Ok(launch(tx, false).spawn()?)
}

// Resolve pending work before opening a profile, touching owner credentials or loading assets.
pub fn start(bundle: &mut PathBuf, pin: &mut String) -> Result<bool> {
    let path = profile()?;
    if !path.join("updates").try_exists()? {
        return Ok(true);
    }
    let store = Store::open(&path)?;
    let ledger = store.ledger()?;
    resolve_start(&store, &ledger, bundle, pin)
}

fn resolve_start(
    store: &Store,
    ledger: &Ledger,
    bundle: &mut PathBuf,
    pin: &mut String,
) -> Result<bool> {
    let mut web = ledger.web.as_ref();
    if let Some(tx) = &ledger.pending {
        ensure!(native::installed()? == tx.installed, "wrong installation");
        if trial() == Some(tx.id) {
            ensure!(
                native::verify(&tx.installed)? == tx.candidate,
                "wrong trial image"
            );
            web = tx.web.as_ref();
        } else {
            let _lock = store.0.lock().context("update in progress")?;
            launch_helper(tx, RECOVER)?;
            return Ok(false);
        }
    }
    if let Some(web) = web {
        ensure!(
            !cfg!(target_os = "macos"),
            "Mac assets must come from signed resources"
        );
        *bundle = store.web(web.id);
        pin.clone_from(&web.pin);
    }
    Ok(true)
}

fn trial() -> Option<Uuid> {
    std::env::var(TRIAL).ok()?.parse().ok()
}

pub fn rendered(store: &Store) -> Result<()> {
    let Some(id) = trial() else { return Ok(()) };
    if store.ledger()?.pending.is_some_and(|tx| tx.id == id) {
        store.0.write("healthy", id.as_bytes())?;
    }
    Ok(())
}

pub fn cleanup(store: &Store, installed: &Path) -> Result<()> {
    let _lock = store.0.lock()?;
    let mut ledger = store.ledger()?;
    if ledger.pending.is_some() {
        bail!("restart pending")
    }
    while let Some(item) = ledger.retire.last() {
        check_work(&item.work, installed)?;
        #[cfg(not(target_os = "macos"))]
        if let Some(id) = item.web {
            ensure!(
                ledger.web.as_ref().is_none_or(|web| web.id != id),
                "active web bundle"
            );
            native::retire(&store.web(id))?;
        }
        native::retire_work(item)?;
        ledger.retire.pop();
        store.save(&ledger)?;
    }
    Ok(())
}

pub fn recover_download(store: &Store) -> Result<()> {
    let _lock = store.0.lock()?;
    let mut ledger = store.ledger()?;
    if let Some(item) = ledger.unfinished.take() {
        ledger.retire.push(item);
        store.save(&ledger)?;
    }
    Ok(())
}

fn check_work(path: &Path, installed: &Path) -> Result<()> {
    let id = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(".checklist-update-"))
        .context("unexpected update directory")?;
    ensure!(
        Uuid::parse_str(id)?.to_string() == id && path.parent() == installed.parent(),
        "wrong installation"
    );
    Ok(())
}

fn verify_helper(tx: &Transaction) -> Result<()> {
    ensure!(
        std::env::current_exe()?.canonicalize()? == tx.helper().canonicalize()?,
        "wrong helper"
    );
    ensure!(
        native::digest(&tx.helper())? == tx.original,
        "helper changed"
    );
    Ok(())
}
