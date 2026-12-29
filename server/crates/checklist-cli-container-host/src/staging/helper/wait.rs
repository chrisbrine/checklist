//! The root side's wait for the helper. The helper leads its own process group, so Git
//! and any process it starts are in that group. Root signals the helper through its
//! pidfd and the group while the helper is not reaped: its PID, and so the group ID,
//! cannot name another process until the reap.

use std::{
    io,
    process::{Child, ExitStatus},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::OwnedSemaphorePermit;

pub(super) fn retain_until_exit(mut child: Child, reservation: OwnedSemaphorePermit) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let pending = Arc::new(Mutex::new(Some((child, reservation))));
    let worker = Arc::clone(&pending);
    let reap = |pending: Arc<Mutex<Option<(Child, OwnedSemaphorePermit)>>>| {
        let (mut child, reservation) = pending.lock().unwrap().take().unwrap();
        if let Err(error) = child.wait()
            && error.raw_os_error() != Some(libc::ECHILD)
        {
            reservation.forget();
        }
    };
    if std::thread::Builder::new()
        .spawn(move || reap(worker))
        .is_err()
    {
        reap(pending);
    }
}

pub(super) fn finish(child: &mut Child, limit: Duration) -> io::Result<ExitStatus> {
    checklist_cli_native_proof::staging_proof::finish_child_group(child, limit)
}

#[cfg(test)]
mod tests;
