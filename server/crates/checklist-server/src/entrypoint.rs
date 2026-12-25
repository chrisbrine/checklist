//! Synchronous mode dispatch compiled inside the library crate so the binary
//! links without re-monomorphizing async server and operator futures.

use crate::base;
use std::{error::Error, ffi::OsString, os::fd::OwnedFd, path::PathBuf};

pub enum RunMode {
    Http,
    MigrateOnly,
    PrivateWorker,
    MoveOperator,
    CutoverOwnerGrant(PathBuf, OsString),
    OwnerProjectGrants(PathBuf, OsString),
    ProtectUpgradeBackup(OsString),
    SealObjectDelta(OsString),
    BrowserAdmin(PathBuf),
}

pub fn run(
    mode: RunMode,
    root: Option<OwnedFd>,
    runtime: &tokio::runtime::Runtime,
    args: &[OsString],
) -> Result<(), Box<dyn Error>> {
    match mode {
        RunMode::Http => runtime.block_on(base::run()),
        RunMode::MigrateOnly => runtime.block_on(base::migrate_only()),
        RunMode::PrivateWorker => runtime.block_on(base::run_private_backup_worker(root)),
        RunMode::CutoverOwnerGrant(plan, digest) => {
            runtime.block_on(base::grant_cutover_owner_project(&plan, &digest))
        }
        RunMode::OwnerProjectGrants(plan, digest) => {
            runtime.block_on(base::grant_owner_projects(&plan, &digest))
        }
        RunMode::ProtectUpgradeBackup(id) => runtime.block_on(base::protect_upgrade_backup(&id)),
        RunMode::SealObjectDelta(request) => {
            runtime.block_on(base::seal_object_delta(&request, root))
        }
        RunMode::BrowserAdmin(socket) => {
            Ok(runtime.block_on(base::run_browser_admin_client(&socket))?)
        }
        RunMode::MoveOperator => Ok(runtime.block_on(
            checklist_store_records::importer::run_private_operator(args),
        )?),
    }
}
