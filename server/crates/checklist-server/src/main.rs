#[cfg(not(test))]
use std::{
    error::Error,
    ffi::{OsStr, OsString},
    os::fd::OwnedFd,
    path::PathBuf,
};

#[cfg(all(not(test), target_os = "linux"))]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[cfg(not(test))]
enum Mode {
    Http,
    Print(String),
    MigrateOnly,
    PrivateWorker(Option<OwnedFd>),
    MoveOperator,
    CutoverOwnerGrant(PathBuf, OsString),
    OwnerProjectGrants(PathBuf, OsString),
    ProtectUpgradeBackup(OsString),
    BrowserAdmin(PathBuf),
}

fn format_version(version: &str, commit: Option<&str>) -> String {
    match commit.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => format!("checklist-server {version} ({value})"),
        None => format!("checklist-server {version}"),
    }
}

#[cfg(not(test))]
fn parse_flag(mode: &OsStr) -> Option<Result<Mode, Box<dyn Error>>> {
    match mode.to_str()? {
        "--version" => Some(Ok(Mode::Print(format_version(
            env!("CARGO_PKG_VERSION"),
            option_env!("CHECKLIST_BUILD_COMMIT"),
        )))),
        "--transfer-edge-sha256" => Some(
            option_env!("CHECKLIST_TRANSFER_EDGE_SHA256")
                .map(|digest| Mode::Print(digest.to_owned()))
                .ok_or_else(|| "this build has no bundled transfer edge digest".into()),
        ),
        "--migrate-only" => Some(Ok(Mode::MigrateOnly)),
        "--private-backup-worker" => Some(Ok(Mode::PrivateWorker(None))),
        "--private-backup-worker-btrfs-fd" => Some(take_btrfs_worker()),
        _ => None,
    }
}

#[cfg(not(test))]
fn take_btrfs_worker() -> Result<Mode, Box<dyn Error>> {
    // SAFETY: Fleet transfers fd 3 to this process. No runtime, thread,
    // connection or child has started, and this is the only adoption.
    let root = unsafe { checklist_object_operations::backups::take_recovery_root() }
        .map_err(|_| "private backup root descriptor unavailable")?;
    Ok(Mode::PrivateWorker(Some(root)))
}

#[cfg(not(test))]
fn parse_pair(mode: &OsStr, arg: &OsStr) -> Option<Mode> {
    match mode.to_str()? {
        "--protect-upgrade-backup" => Some(Mode::ProtectUpgradeBackup(arg.to_os_string())),
        "--browser-admin-client" => Some(Mode::BrowserAdmin(PathBuf::from(arg))),
        _ => None,
    }
}

#[cfg(not(test))]
fn parse_mode(args: &[OsString]) -> Result<Mode, Box<dyn Error>> {
    match args {
        [] => Ok(Mode::Http),
        [mode] => parse_flag(mode).unwrap_or_else(invalid_args),
        [mode, arg] => parse_pair(mode, arg).map(Ok).unwrap_or_else(invalid_args),
        [mode, plan, digest] if mode == "--post-promotion-owner-grant" => {
            Ok(Mode::CutoverOwnerGrant(PathBuf::from(plan), digest.clone()))
        }
        [mode, plan, digest] if mode == "--owner-project-grants" => Ok(Mode::OwnerProjectGrants(
            PathBuf::from(plan),
            digest.clone(),
        )),
        [mode, ..] if mode == "move-import" || mode == "move-restore" => Ok(Mode::MoveOperator),
        _ => invalid_args(),
    }
}

#[cfg(not(test))]
fn invalid_args() -> Result<Mode, Box<dyn Error>> {
    Err("expected no arguments, --migrate-only, --version or another supported server mode, including --owner-project-grants PLAN SHA256".into())
}

#[cfg(not(test))]
fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let mode = parse_mode(&args)?;
    if let Mode::Print(message) = &mode {
        println!("{message}");
        return Ok(());
    }
    let mut builder = match &mode {
        Mode::MigrateOnly | Mode::ProtectUpgradeBackup(_) => {
            tokio::runtime::Builder::new_current_thread()
        }
        Mode::PrivateWorker(_) => {
            let mut worker = tokio::runtime::Builder::new_multi_thread();
            worker.worker_threads(4).max_blocking_threads(16);
            worker
        }
        _ => tokio::runtime::Builder::new_multi_thread(),
    };
    let runtime = builder.enable_all().build()?;
    run_mode(mode, &runtime, &args)
}

#[cfg(not(test))]
fn run_mode(
    mode: Mode,
    runtime: &tokio::runtime::Runtime,
    args: &[std::ffi::OsString],
) -> Result<(), Box<dyn Error>> {
    match mode {
        Mode::Http => runtime.block_on(checklist_server::base::run()),
        Mode::Print(_) => unreachable!(),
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
        Mode::ProtectUpgradeBackup(backup_id) => {
            runtime.block_on(checklist_server::base::protect_upgrade_backup(&backup_id))
        }
        Mode::BrowserAdmin(socket) => {
            runtime.block_on(checklist_server::base::run_browser_admin_client(&socket))?;
            Ok(())
        }
        Mode::MoveOperator => {
            runtime.block_on(checklist_store_records::importer::run_private_operator(
                args,
            ))?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::format_version;

    #[test]
    fn format_version_handles_optional_commit() {
        assert_eq!(format_version("0.1.0", None), "checklist-server 0.1.0");
        assert_eq!(
            format_version("0.1.0", Some("  ")),
            "checklist-server 0.1.0"
        );
        assert_eq!(
            format_version("0.1.0", Some("6cd17b5e")),
            "checklist-server 0.1.0 (6cd17b5e)"
        );
    }
}
