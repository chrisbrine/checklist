//! macOS host-side staging, privilege-drop, and workspace evidence operations.

use super::{capture_budget, read_bounded_frame};
use crate::{
    BoundWorkspace,
    evidence_workspace::{
        EvidenceWorkspacePaths, InspectOutcome, InspectSpec, WorkspaceHashResult,
        hash_file_from_dir, inspect_file_from_dir, parse_evidence_selector, prepare_evidence_dirs,
        stage_file_from_dir,
    },
};
use checklist_client::commands::BrokerBinding;
use std::{
    fs::{File, OpenOptions, Permissions},
    io::{self, Seek, Write},
    os::{
        fd::AsFd,
        unix::{fs::{MetadataExt, OpenOptionsExt, PermissionsExt}, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const FRAME_LIMIT: u64 = 64 * 1024;
const ALLOWED_CODES: [&str; 8] = [
    "FILE_ACCESS_REQUIRED", "FILE_TOO_LARGE", "SOURCE_CHANGED", "SOURCE_PATH_OUTSIDE_SCOPE",
    "SCRATCH_EVIDENCE_REFUSED", "INVALID_INPUT", "SOURCE_CAPTURE_TIMEOUT", "ROOT_MISMATCH",
];

#[derive(Clone, Copy)]
pub enum MacOp<'a> {
    Stage,
    EvidenceInit { base: &'a Path, task_id: &'a str, attempt_id: &'a str },
    EvidenceStage { base: &'a Path, task_id: &'a str, attempt_id: &'a str },
    Hash,
    Inspect { expected_size: u64, expected_sha256: &'a str, offset: u64, length: u64 },
}

pub struct MacStageInput<'a> {
    pub user: (u32, u32), pub workspace: &'a Path, pub binding: &'a BrokerBinding,
    pub path: &'a str, pub limit: u64, pub budget_ms: u64, pub op: MacOp<'a>,
}

pub enum MacOpOutput {
    EvidenceInit { evidence_dir: PathBuf, scratch_dir: PathBuf },
    EvidenceStage { size: u64, sha256: String },
    Hash(WorkspaceHashResult),
    Inspect(InspectOutcome),
}

pub enum MacEvidenceInfo {
    Available { task_id: String, attempt_id: String, evidence_dir: String, scratch_dir: String },
    Unavailable { task_id: String, attempt_id: Option<String>, reason: &'static str },
}

pub fn mac_refused() -> io::Error { io::Error::other("FILE_ACCESS_REQUIRED") }
pub fn mac_allowed_code(value: &str) -> &'static str {
    ALLOWED_CODES.into_iter().find(|c| *c == value).unwrap_or(ALLOWED_CODES[0])
}
pub fn mac_known_code(value: &str) -> io::Error { io::Error::other(mac_allowed_code(value)) }
pub fn mac_credential_ids() -> [(u32, u32); 2] {
    // SAFETY: these calls read current process credentials.
    unsafe { [(libc::getuid(), libc::getgid()), (libc::geteuid(), libc::getegid())] }
}
pub fn read_mac_frame() -> io::Result<Vec<u8>> { read_bounded_frame(io::stdin(), FRAME_LIMIT) }
pub fn mac_stdout_file() -> io::Result<File> { Ok(File::from(io::stdout().as_fd().try_clone_to_owned()?)) }
pub fn verify_mac_stage(file: &mut File, size: u64, limit: u64) -> io::Result<()> {
    if size > limit || file.metadata()?.len() != size { return Err(mac_refused()); }
    file.rewind()
}

pub fn spawn_mac_stage(
    cli_path: &str,
    (uid, gid): (u32, u32),
    encoded: &[u8],
    budget_ms: u64,
    extract_refused: impl FnOnce(&[u8]) -> Option<String>,
) -> io::Result<(File, Vec<u8>)> {
    if encoded.len() as u64 > FRAME_LIMIT || budget_ms == 0 { return Err(mac_refused()); }
    let file = BoundWorkspace::staging_output()?;
    let mut command = Command::new(cli_path);
    command.arg("mac-workspace-stage").env_clear().stdin(Stdio::piped())
        .stdout(file.try_clone()?).stderr(Stdio::piped());
    // SAFETY: this child calls only credential syscalls with copied IDs before exec.
    unsafe { command.pre_exec(move || drop_privileges(uid, gid)) };
    let mut child = command.spawn()?;
    if let Err(error) = child.stdin.take().ok_or_else(mac_refused)?.write_all(encoded) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    let result = child.wait_with_output()?;
    if !result.status.success() {
        return Err(extract_refused(&result.stderr).map_or_else(mac_refused, |c| mac_known_code(&c)));
    }
    Ok((file, result.stderr))
}

fn drop_privileges(uid: u32, gid: u32) -> io::Result<()> {
    if uid == 0 || gid == 0 { return Err(mac_refused()); }
    // SAFETY: group storage is live. This changes only the dedicated child.
    if unsafe { libc::setgroups(1, &gid) != 0 || libc::setgid(gid) != 0 || libc::setuid(uid) != 0 } {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn check_mac_credentials(user: (u32, u32), ids: [(u32, u32); 2]) -> io::Result<()> {
    if user.0 == 0 || user.1 == 0 || ids != [user; 2] { return Err(mac_refused()); }
    Ok(())
}

pub fn mac_capture(
    user: (u32, u32), workspace: &Path, binding: &BrokerBinding,
    (path, limit, budget_ms): (&str, u64, u64), ids: [(u32, u32); 2], destination: &mut File,
) -> io::Result<(u64, String)> {
    check_mac_credentials(user, ids)?;
    let live = capture_budget(budget_ms.min(46_000));
    BoundWorkspace::from_observed_root(workspace, binding)?.write_stage(path, limit, destination, live)
}

pub fn run_mac_op(
    input: &MacStageInput<'_>,
    ids: [(u32, u32); 2],
    destination: &mut File,
) -> io::Result<MacOpOutput> {
    check_mac_credentials(input.user, ids)?;
    let live = capture_budget(input.budget_ms.min(240_000));
    match input.op {
        MacOp::EvidenceInit { base, task_id, attempt_id } => {
            let p = prepare_mac_evidence(base, input, task_id, attempt_id)?;
            Ok(MacOpOutput::EvidenceInit { evidence_dir: p.evidence_dir, scratch_dir: p.scratch_dir })
        }
        MacOp::EvidenceStage { base, task_id, attempt_id } => {
            run_mac_evidence_stage(base, input, (task_id, attempt_id), destination, live)
        }
        MacOp::Hash => {
            with_pinned_workspace(input, |dir, rel| hash_file_from_dir(dir, rel, live)).map(MacOpOutput::Hash)
        }
        MacOp::Inspect { expected_size, expected_sha256, offset, length } => with_pinned_workspace(
            input,
            |dir, relative_path| {
                let spec = InspectSpec { relative_path, expected_size, expected_sha256, offset, length };
                inspect_file_from_dir(dir, &spec, destination, live)
            },
        ).map(MacOpOutput::Inspect),
        MacOp::Stage => Err(mac_refused()),
    }
}

fn prepare_mac_evidence(
    base: &Path, input: &MacStageInput<'_>, task_id: &str, attempt_id: &str,
) -> io::Result<EvidenceWorkspacePaths> {
    ensure_private_base(base, input.user)?;
    prepare_evidence_dirs(base, Some(input.workspace), task_id, attempt_id)
}

fn run_mac_evidence_stage(
    base: &Path,
    input: &MacStageInput<'_>,
    (task_id, attempt_id): (&str, &str),
    destination: &mut File,
    live: impl Fn() -> io::Result<()>,
) -> io::Result<MacOpOutput> {
    let p = prepare_mac_evidence(base, input, task_id, attempt_id)?;
    let rel = parse_evidence_selector(&p.evidence_dir, &p.scratch_dir, input.path)?;
    let dir = open_dir_nofollow(&p.evidence_dir)?;
    let (size, sha256) = stage_file_from_dir(&dir, &rel, input.limit, destination, live)?;
    Ok(MacOpOutput::EvidenceStage { size, sha256 })
}

fn with_pinned_workspace<T>(
    input: &MacStageInput<'_>,
    op: impl FnOnce(&File, &str) -> io::Result<T>,
) -> io::Result<T> {
    let (root, dir) = open_pinned_workspace(input.workspace, input.binding)?;
    let rel = relative_in_ws(input.workspace, input.path)?;
    let out = op(&dir, rel)?;
    root.verify()?;
    Ok(out)
}

fn ensure_private_base(base: &Path, user: (u32, u32)) -> io::Result<()> {
    match std::fs::create_dir(base) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let dir = open_dir_nofollow(base)?;
    let meta = dir.metadata()?;
    if !meta.file_type().is_dir() || (meta.uid(), meta.gid()) != user { return Err(mac_refused()); }
    dir.set_permissions(Permissions::from_mode(0o700))
}

fn open_dir_nofollow(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC).open(path)
}

fn open_pinned_workspace(workspace: &Path, binding: &BrokerBinding) -> io::Result<(BoundWorkspace, File)> {
    let root = BoundWorkspace::from_observed_root(workspace, binding)?;
    let dir = open_dir_nofollow(workspace)?;
    let meta = dir.metadata()?;
    if !root.matches_identity(meta.dev(), meta.ino()) { return Err(io::Error::other("ROOT_MISMATCH")); }
    Ok((root, dir))
}

fn relative_in_ws<'a>(workspace: &Path, path: &'a str) -> io::Result<&'a str> {
    let p = Path::new(path);
    if !p.is_absolute() { return Ok(path); }
    p.strip_prefix(workspace).ok().and_then(Path::to_str)
        .ok_or_else(|| io::Error::other("SOURCE_PATH_OUTSIDE_SCOPE"))
}
