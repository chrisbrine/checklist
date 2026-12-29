//! Root-side wait for the staging helper (pidfd/group signal + permit retention).

use std::{
    io,
    process::{Child, ExitStatus},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::OwnedSemaphorePermit;

pub(super) fn retain_until_exit(mut child: Child, reservation: OwnedSemaphorePermit) {
    if matches!(retry_eintr(|| child.try_wait()), Ok(Some(_))) {
        return;
    }
    let pending = Arc::new(Mutex::new(Some((child, reservation))));
    let worker = Arc::clone(&pending);
    let reap = |p: Arc<Mutex<Option<(Child, OwnedSemaphorePermit)>>>| {
        let (mut c, r) = p.lock().unwrap().take().unwrap();
        reap_with(|| c.wait(), r);
    };
    if std::thread::Builder::new()
        .spawn(move || reap(worker))
        .is_err()
    {
        reap(pending);
    }
}

fn retry_eintr<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match op() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

fn reap_with(wait: impl FnMut() -> io::Result<ExitStatus>, reservation: OwnedSemaphorePermit) {
    if let Err(e) = retry_eintr(wait)
        && e.raw_os_error() != Some(libc::ECHILD)
    {
        reservation.forget();
    }
}

pub(super) fn finish(child: &mut Child, limit: Duration) -> io::Result<ExitStatus> {
    checklist_cli_native_proof::staging_proof::finish_child_group(child, limit)
}

#[cfg(test)]
mod tests;
