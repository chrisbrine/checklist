#[cfg(not(test))]
use std::{error::Error, os::fd::OwnedFd};

#[cfg(all(not(test), target_os = "linux"))]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[cfg(not(test))]
enum Mode {
    Http,
    PrivateWorker(Option<OwnedFd>),
    MoveOperator,
}

#[cfg(not(test))]
fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let mode = match args.as_slice() {
        [] => Mode::Http,
        [mode] if mode == "--private-backup-worker" => Mode::PrivateWorker(None),
        [mode, ..] if mode == "move-import" || mode == "move-restore" => Mode::MoveOperator,
        [mode] if mode == "--private-backup-worker-btrfs-fd" => {
            // SAFETY: Fleet transfers fd 3 to this process. No runtime, thread,
            // connection or child has started, and this is the only adoption.
            let root = unsafe { checklist_object_operations::backups::take_recovery_root() }
                .map_err(|_| "private backup root descriptor unavailable")?;
            Mode::PrivateWorker(Some(root))
        }
        _ => return Err(
            "expected no arguments, --private-backup-worker or --private-backup-worker-btrfs-fd"
                .into(),
        ),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    match mode {
        Mode::Http => runtime.block_on(checklist_server::base::run()),
        Mode::PrivateWorker(root) => {
            runtime.block_on(checklist_server::base::run_private_backup_worker(root))
        }
        Mode::MoveOperator => {
            runtime.block_on(checklist_store_records::importer::run_private_operator(
                &args,
            ))?;
            Ok(())
        }
    }
}
