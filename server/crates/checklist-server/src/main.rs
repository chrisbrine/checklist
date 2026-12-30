use std::error::Error;
use std::ffi::{OsStr, OsString};
#[cfg(not(test))]
use std::os::fd::OwnedFd;
use std::path::PathBuf;

#[cfg(all(not(test), target_os = "linux"))]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;
#[cfg(all(
    target_os = "linux",
    not(target_env = "musl"),
    not(feature = "jemalloc-profiling")
))]
const LINUX_JEMALLOC_CONF: &[u8; 73] =
    b"background_thread:true,dirty_decay_ms:1000,muzzy_decay_ms:2000,narenas:4\0";
#[cfg(all(
    target_os = "linux",
    not(target_env = "musl"),
    feature = "jemalloc-profiling"
))]
const LINUX_JEMALLOC_CONF: &[u8; 119] = b"background_thread:true,dirty_decay_ms:1000,muzzy_decay_ms:2000,narenas:4,prof:true,prof_active:false,lg_prof_sample:19\0";
#[cfg(all(
    target_os = "linux",
    target_env = "musl",
    not(feature = "jemalloc-profiling")
))]
const LINUX_JEMALLOC_CONF: &[u8; 50] = b"dirty_decay_ms:1000,muzzy_decay_ms:2000,narenas:4\0";
#[cfg(all(
    target_os = "linux",
    target_env = "musl",
    feature = "jemalloc-profiling"
))]
const LINUX_JEMALLOC_CONF: &[u8; 96] =
    b"dirty_decay_ms:1000,muzzy_decay_ms:2000,narenas:4,prof:true,prof_active:false,lg_prof_sample:19\0";
#[cfg(all(not(test), target_os = "linux"))]
#[unsafe(export_name = "_rjem_malloc_conf")]
#[used]
static MALLOC_CONF: &[u8; LINUX_JEMALLOC_CONF.len()] = LINUX_JEMALLOC_CONF;

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
enum Mode {
    Http,
    Print(String),
    MigrateOnly,
    PrivateWorker(bool),
    MoveOperator,
    CutoverOwnerGrant(PathBuf, OsString),
    OwnerProjectGrants(PathBuf, OsString),
    ProtectUpgradeBackup(OsString),
    SealObjectDelta(OsString, bool),
    BrowserAdmin(PathBuf),
}

fn format_version(version: &str, commit: Option<&str>) -> String {
    match commit.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => format!("checklist-server {version} ({value})"),
        None => format!("checklist-server {version}"),
    }
}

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
        "--private-backup-worker" => Some(Ok(Mode::PrivateWorker(false))),
        "--private-backup-worker-btrfs-fd" => Some(Ok(Mode::PrivateWorker(true))),
        _ => None,
    }
}

#[cfg(not(test))]
fn take_btrfs_root() -> Result<OwnedFd, Box<dyn Error>> {
    // SAFETY: Fleet transfers fd 3 to this process. No runtime, thread,
    // connection or child has started, and this is the only adoption.
    unsafe { checklist_object_operations::backups::take_recovery_root() }
        .map_err(|_| "private backup root descriptor unavailable".into())
}

fn parse_pair(mode: &OsStr, arg: &OsStr) -> Option<Mode> {
    match mode.to_str()? {
        "--protect-upgrade-backup" => Some(Mode::ProtectUpgradeBackup(arg.to_os_string())),
        "--seal-object-delta" => Some(Mode::SealObjectDelta(arg.to_os_string(), false)),
        "--seal-object-delta-btrfs-fd" => Some(Mode::SealObjectDelta(arg.to_os_string(), true)),
        "--browser-admin-client" => Some(Mode::BrowserAdmin(PathBuf::from(arg))),
        _ => None,
    }
}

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
    let _ = rustls::crypto::ring::default_provider().install_default();
    let root = match &mode {
        Mode::PrivateWorker(true) | Mode::SealObjectDelta(_, true) => Some(take_btrfs_root()?),
        _ => None,
    };
    use tokio::runtime::Builder;
    let mut builder = match &mode {
        Mode::MigrateOnly | Mode::ProtectUpgradeBackup(_) => Builder::new_current_thread(),
        Mode::PrivateWorker(_) | Mode::SealObjectDelta(_, _) => {
            let mut b = Builder::new_multi_thread();
            b.worker_threads(4).max_blocking_threads(16);
            b
        }
        _ => Builder::new_multi_thread(),
    };
    run_mode(mode, root, &builder.enable_all().build()?, &args)
}

#[cfg(not(test))]
fn run_mode(
    mode: Mode,
    root: Option<OwnedFd>,
    runtime: &tokio::runtime::Runtime,
    args: &[OsString],
) -> Result<(), Box<dyn Error>> {
    use checklist_server::entrypoint::{RunMode, run};
    let mode = match mode {
        Mode::Http => RunMode::Http,
        Mode::Print(_) => unreachable!(),
        Mode::MigrateOnly => RunMode::MigrateOnly,
        Mode::PrivateWorker(_) => RunMode::PrivateWorker,
        Mode::CutoverOwnerGrant(plan, digest) => RunMode::CutoverOwnerGrant(plan, digest),
        Mode::OwnerProjectGrants(plan, digest) => RunMode::OwnerProjectGrants(plan, digest),
        Mode::ProtectUpgradeBackup(id) => RunMode::ProtectUpgradeBackup(id),
        Mode::SealObjectDelta(request, _) => RunMode::SealObjectDelta(request),
        Mode::BrowserAdmin(socket) => RunMode::BrowserAdmin(socket),
        Mode::MoveOperator => RunMode::MoveOperator,
    };
    run(mode, root, runtime, args)
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
