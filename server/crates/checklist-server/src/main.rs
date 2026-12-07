#[cfg(not(test))]
use std::{error::Error, ffi::OsString, os::fd::OwnedFd, path::PathBuf};

#[cfg(all(not(test), target_os = "linux"))]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[cfg(not(test))]
enum Mode {
    Http,
    MigrateOnly,
    PrivateWorker(Option<OwnedFd>),
    MoveOperator,
    CutoverOwnerGrant(PathBuf, OsString),
    OwnerProjectGrants(PathBuf, OsString),
}

#[cfg(not(test))]
fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let mode = match args.as_slice() {
        [] => Mode::Http,
        [mode] if mode == "--migrate-only" => Mode::MigrateOnly,
        [mode] if mode == "--private-backup-worker" => Mode::PrivateWorker(None),
        [mode, plan, digest] if mode == "--post-promotion-owner-grant" => {
            Mode::CutoverOwnerGrant(PathBuf::from(plan), digest.clone())
        }
        [mode, plan, digest] if mode == "--owner-project-grants" => {
            Mode::OwnerProjectGrants(PathBuf::from(plan), digest.clone())
        }
        [mode, ..] if mode == "move-import" || mode == "move-restore" => Mode::MoveOperator,
        [mode] if mode == "--private-backup-worker-btrfs-fd" => {
            // SAFETY: Fleet transfers fd 3 to this process. No runtime, thread,
            // connection or child has started, and this is the only adoption.
            let root = unsafe { checklist_object_operations::backups::take_recovery_root() }
                .map_err(|_| "private backup root descriptor unavailable")?;
            Mode::PrivateWorker(Some(root))
        }
        _ => {
            return Err(
                "expected no arguments, --migrate-only or another supported server mode, including --owner-project-grants PLAN SHA256".into(),
            );
        }
    };
    let mut builder = if matches!(mode, Mode::MigrateOnly) {
        tokio::runtime::Builder::new_current_thread()
    } else {
        tokio::runtime::Builder::new_multi_thread()
    };
    let runtime = builder.enable_all().build()?;
    match mode {
        Mode::Http => runtime.block_on(checklist_server::base::run()),
        Mode::MigrateOnly => runtime.block_on(checklist_server::base::migrate_only()),
        Mode::PrivateWorker(root) => {
            runtime.block_on(checklist_server::base::run_private_backup_worker(root))
        }
        Mode::CutoverOwnerGrant(plan, digest) => runtime.block_on(
            checklist_server::base::grant_cutover_owner_project(&plan, &digest),
        ),
        Mode::OwnerProjectGrants(plan, digest) => {
            runtime.block_on(checklist_server::base::grant_owner_projects(&plan, &digest))
        }
        Mode::MoveOperator => {
            runtime.block_on(checklist_store_records::importer::run_private_operator(
                &args,
            ))?;
            Ok(())
        }
    }
}
