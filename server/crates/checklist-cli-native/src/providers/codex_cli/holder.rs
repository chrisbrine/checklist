//! Match the kernel's connected endpoint to a single observed descriptor holder.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::ChannelOwner;

use std::{
    fs::{self, ReadDir},
    io,
    path::Path,
    time::{Duration, Instant},
};

const INVENTORY_BUDGET: Duration = Duration::from_millis(750);

pub(crate) async fn verify_around_exchange<T>(
    verify: impl Fn() -> io::Result<()>,
    exchange: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    verify()?;
    let reply = exchange.await?;
    verify()?;
    Ok(reply)
}

pub(super) fn stage_verified_file<T>(
    verify: impl FnOnce() -> io::Result<()>,
    stage: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    verify()?;
    stage()
}

fn unavailable() -> io::Error {
    io::Error::other("Linux broker endpoint ownership unavailable")
}

fn verify_inventory(proc: &Path, expected: i32, inode: u32) -> io::Result<()> {
    let deadline = Instant::now() + INVENTORY_BUDGET;
    let link = format!("socket:[{inode}]");
    let mut found = false;
    for process in fs::read_dir(proc)? {
        let process = process?;
        let Some(pid) = process
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok())
        else {
            continue;
        };
        if !process_holds(&process.path(), &link, deadline)? {
            continue;
        }
        if pid != expected {
            return Err(unavailable());
        }
        found = true;
    }
    found.then_some(()).ok_or_else(unavailable)
}

fn process_holds(process: &Path, link: &str, deadline: Instant) -> io::Result<bool> {
    let Some(threads) = inventory(&process.join("task"))? else {
        return Ok(false);
    };
    let mut found = false;
    for thread in threads {
        let thread = thread?;
        let Some(descriptors) = inventory(&thread.path().join("fd"))? else {
            continue;
        };
        found |= thread_holds(descriptors, link, deadline)?;
    }
    Ok(found)
}

fn thread_holds(descriptors: ReadDir, link: &str, deadline: Instant) -> io::Result<bool> {
    for entry in descriptors {
        if Instant::now() >= deadline {
            return Err(unavailable());
        }
        let target = match fs::read_link(entry?.path()) {
            Ok(target) => target,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if target == Path::new(link) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn inventory(path: &Path) -> io::Result<Option<ReadDir>> {
    match fs::read_dir(path) {
        Ok(entries) => Ok(Some(entries)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tokio::sync::oneshot;

    fn descriptor_inventory() -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("cl-holder-{}", uuid::Uuid::new_v4()));
        let shim = root.join("20/task/21/fd");
        let sibling = root.join("30/task/31/fd");
        let empty = root.join("30/task/30/fd");
        for path in [&shim, &sibling, &empty] {
            fs::create_dir_all(path).unwrap();
        }
        symlink("socket:[45]", shim.join("8")).unwrap();
        symlink("socket:[54]", sibling.join("2")).unwrap();
        root
    }

    #[test]
    fn linux_broker_inventory_requires_the_exact_sole_process_holder() {
        let root = descriptor_inventory();
        let sole = verify_inventory(&root, 20, 45);
        let missing = verify_inventory(&root, 20, 111);
        let wrong = verify_inventory(&root, 30, 45);

        symlink("socket:[45]", root.join("30/task/31/fd/3")).unwrap();
        let shared = verify_inventory(&root, 20, 45);
        fs::remove_dir_all(root).unwrap();
        assert!(sole.is_ok());
        assert!(missing.is_err());
        assert!(wrong.is_err());
        assert!(shared.is_err());
    }

    #[tokio::test]
    async fn linux_broker_refuses_a_second_holder_appearing_during_the_reply() {
        let root = descriptor_inventory();
        let (started, waiting) = oneshot::channel();
        let (respond, reply) = oneshot::channel();
        let exchange = verify_around_exchange(
            || verify_inventory(&root, 20, 45),
            await_reply(started, reply),
        );
        let supervisor = add_holder_before_reply(&root, waiting, respond);
        let (result, ()) = tokio::join!(exchange, supervisor);
        fs::remove_dir_all(root).unwrap();
        assert!(result.is_err());
    }

    #[test]
    fn linux_broker_staging_rechecks_the_holder_after_request_admission() {
        let root = descriptor_inventory();
        let verify = || verify_inventory(&root, 20, 45);
        let admitted = verify();
        symlink("socket:[45]", root.join("30/task/31/fd/3")).unwrap();
        let staged = stage_verified_file(verify, unexpected_stage);
        fs::remove_dir_all(root).unwrap();
        assert!(admitted.is_ok());
        assert!(staged.is_err());
    }

    #[tokio::test]
    async fn linux_broker_revoked_launch_blocks_request_and_file_stage() {
        let changed = || Err(io::Error::other("fixture launch changed"));
        let request = verify_around_exchange(changed, unexpected_dispatch()).await;
        let staged = stage_verified_file(changed, unexpected_stage);
        assert!(request.is_err());
        assert!(staged.is_err());
    }

    fn unexpected_stage() -> io::Result<()> {
        panic!("a file was staged after the authority check should have refused")
    }

    async fn unexpected_dispatch() -> io::Result<()> {
        panic!("a request ran after the authority check should have refused")
    }

    async fn await_reply(
        started: oneshot::Sender<()>,
        reply: oneshot::Receiver<&str>,
    ) -> io::Result<()> {
        started.send(()).unwrap();
        assert_eq!(reply.await.map_err(io::Error::other)?, "verified binding");
        Ok(())
    }

    async fn add_holder_before_reply(
        root: &Path,
        waiting: oneshot::Receiver<()>,
        respond: oneshot::Sender<&str>,
    ) {
        waiting.await.unwrap();
        symlink("socket:[45]", root.join("30/task/31/fd/3")).unwrap();
        respond.send("verified binding").unwrap();
    }
}
