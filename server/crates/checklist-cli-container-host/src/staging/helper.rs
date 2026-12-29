//! The host supplies request, output and report files on descriptors 0, 1 and 2.
//! The helper drops to the provider user before accessing the container directory
//! on descriptor 3 (file jobs only) or any workspace path.

use super::{SUBCOMMAND, credentials_match, dropped_cleanly, refused, selector};
pub(crate) use checklist_cli_capture::evidence_ops::FileStageRequest as Request;
pub(super) use checklist_cli_capture::evidence_ops::linux_error_code as code;
use checklist_cli_capture::{
    CapturedSource,
    evidence_ops::{
        LINUX_FILE_LIMIT as FILE_LIMIT_BYTES, LINUX_FRAME_LIMIT as FRAME_LIMIT,
        LINUX_SOURCE_REPORT_FRAME_LIMIT as SOURCE_REPORT_FRAME_LIMIT, OpRequest,
        SourceLimitDetails, arm_linux_alarm, capture_budget as budget,
        check_source_selection_limits, drop_privileges_linux, extract_limit_details,
        known_linux_error as known, limit_error, linux_credential_ids as credential_ids,
        prepare_linux_child, read_bounded_frame, unnamed_tmpfile as unnamed_output,
        verify_staged_output,
    },
    evidence_workspace::{run_dir_op, stage_file_from_dir},
};
use checklist_client::commands::mcp::channel::StagedFile;
#[cfg(test)]
use ring::digest;
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(test)]
use std::io::Read;
#[cfg(test)]
use std::os::unix::fs::MetadataExt;
use std::{
    fs::File,
    io::{self, Seek, Write},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::process::{CommandExt, ExitStatusExt},
    },
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

mod receive;
pub(crate) use receive::open_attachment;

const WORKSPACE_FD: i32 = 3;
const FILE_BUDGET_MS: u64 = 46_000;
const SOURCE_BUDGET_MS: u64 = 240_000;
const ALARM_MARGIN_MS: u64 = 1_000;
const WAIT_MARGIN_MS: u64 = 5_000;
pub(super) const FILE_LIMIT: u64 = FILE_LIMIT_BYTES;
static FILE_STAGES: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(2)));

/// The one frame on the helper's standard input.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Job {
    /// Copy one file beneath descriptor 3.
    File(Request),
    /// Capture the Git workspace at a host path, in an empty network namespace.
    Source(SourceRequest),
    /// Receive verified attachment bytes, then publish them inside descriptor 3.
    Receive(receive::Request),
    /// Run a directory operation (evidence init/stage, zero-copy hash, or verified inspect).
    Op(OpRequest),
}

impl Job {
    fn limits(&self) -> ((u32, u32), u64) {
        match self {
            Self::File(request) => (request.user, request.budget_ms.min(FILE_BUDGET_MS)),
            Self::Source(request) => (request.user, request.budget_ms.min(SOURCE_BUDGET_MS)),
            Self::Receive(request) => (request.user, request.budget_ms.min(900_000)),
            Self::Op(request) => (request.user, request.budget_ms.min(SOURCE_BUDGET_MS)),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Report {
    Staged { size: u64, sha256: String },
    Captured(Box<CapturedSource>),
    Received,
    Json(Value),
    Refused(String),
    RefusedLimit(SourceLimitDetails),
}

fn reserve_file() -> io::Result<OwnedSemaphorePermit> {
    Arc::clone(&FILE_STAGES)
        .try_acquire_owned()
        .map_err(|_| refused("SOURCE_CAPTURE_IN_PROGRESS"))
}

/// Run the helper for `request` with the open `workspace` directory.
pub(crate) fn invoke(
    request: &Request,
    workspace: &OwnedFd,
) -> io::Result<(StagedFile, u64, String)> {
    let reservation = reserve_file()?;
    let (report, mut output) = exchange(&Job::File(request.clone()), Some(workspace), reservation)?;
    let Report::Staged { size, sha256 } = report else {
        return Err(access());
    };
    verify_staged_output(&mut output, size, request.limit)?;
    Ok((output, size, sha256))
}

pub(crate) fn invoke_op(
    dir: &OwnedFd,
    user: (u32, u32),
    op: Value,
    budget_ms: u64,
) -> io::Result<(StagedFile, Value)> {
    let request = OpRequest {
        user,
        op,
        budget_ms,
    };
    let (report, mut output) = exchange(&Job::Op(request), Some(dir), reserve_file()?)?;
    let Report::Json(value) = report else {
        return Err(access());
    };
    output.rewind()?;
    Ok((output, value))
}

fn encode_job(job: &Job) -> io::Result<(Vec<u8>, u64)> {
    if let Job::Source(req) = job {
        check_source_selection_limits(&req.include_paths, &req.additional_paths)?;
    }
    let encoded = serde_json::to_vec(job).map_err(|_| access())?;
    let budget_ms = job.limits().1;
    if encoded.len() as u64 > FRAME_LIMIT || budget_ms == 0 { return Err(access()); }
    Ok((encoded, budget_ms))
}

fn report_frame_limit(job: &Job) -> u64 {
    if matches!(job, Job::Source(_)) { SOURCE_REPORT_FRAME_LIMIT } else { FRAME_LIMIT }
}

/// Start the helper with `job`, give it `workspace` as descriptor 3, wait for it, and
/// give back its report and its output file. A refusal comes back as its code.
fn exchange(
    job: &Job,
    workspace: Option<&OwnedFd>,
    reservation: OwnedSemaphorePermit,
) -> io::Result<(Report, StagedFile)> {
    let (encoded, budget_ms) = encode_job(job)?;
    let mut input = unnamed_output()?;
    input.write_all(&encoded)?;
    input.rewind()?;
    let (output, mut report_file) = (unnamed_output()?, unnamed_output()?);
    let mut child = spawn(workspace, input, &output, report_file.try_clone()?, matches!(job, Job::Source(_)))?;
    let timeout = Duration::from_millis(budget_ms + WAIT_MARGIN_MS);
    let status = match wait::finish(&mut child, timeout) {
        Ok(status) => status,
        Err(error) => {
            drop(output);
            wait::retain_until_exit(child, reservation);
            return Err(error);
        }
    };
    report_file.rewind()?;
    let report = read_bounded_frame(&mut report_file, report_frame_limit(job))?;
    Ok((read_report(job, status, &report)?, StagedFile::new(output, reservation)))
}

fn read_report(job: &Job, status: ExitStatus, report: &[u8]) -> io::Result<Report> {
    match serde_json::from_slice(report) {
        Ok(Report::Refused(code)) => Err(known(&code)),
        Ok(Report::RefusedLimit(d)) => Err(d.canonicalize().map(limit_error).unwrap_or_else(access)),
        Ok(report) if status.success() => Ok(report),
        _ if matches!(job, Job::Source(_)) && status.signal() == Some(libc::SIGABRT) => Err(refused("SOURCE_CAPTURE_HELPER_ABORTED")),
        _ => Err(access()),
    }
}

/// Start the helper as the leader of a new process group. `isolate` gives it a new,
/// empty network namespace (only `lo`, down) while it still runs as root.
fn spawn(
    workspace: Option<&OwnedFd>,
    input: File,
    output: &File,
    report: File,
    isolate: bool,
) -> io::Result<Child> {
    let raw = workspace.map(AsRawFd::as_raw_fd);
    if raw.is_some_and(|raw| raw <= 2) {
        return Err(access());
    }
    let mut command = Command::new("/proc/self/exe");
    command
        .arg(SUBCOMMAND)
        .env_clear()
        .current_dir("/")
        .process_group(0)
        .stdin(Stdio::from(input))
        .stdout(output.try_clone()?)
        .stderr(Stdio::from(report));
    // SAFETY: the forked child uses only system calls on its own state.
    unsafe {
        command.pre_exec(move || prepare_linux_child(raw, WORKSPACE_FD, isolate, memory::limit))
    };
    command.spawn()
}

/// The helper entry point. It always writes one report and returns `Ok` when it could.
pub fn run() -> io::Result<()> {
    let report = stage().unwrap_or_else(|e| {
        extract_limit_details(&e).cloned().map(Report::RefusedLimit).unwrap_or_else(|| Report::Refused(code(&e).to_owned()))
    });
    serde_json::to_writer(io::stderr().lock(), &report).map_err(io::Error::other)
}

fn stage() -> io::Result<Report> {
    let bytes = read_bounded_frame(io::stdin(), FRAME_LIMIT)?;
    let job: Job = serde_json::from_slice(&bytes).map_err(|_| access())?;
    let (user, budget_ms) = job.limits();
    arm_linux_alarm(budget_ms, ALARM_MARGIN_MS);
    drop_privileges_linux(user, dropped_cleanly)?;
    let mut destination = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    match job {
        Job::File(request) => {
            // SAFETY: descriptor 3 is the workspace directory placed for this process alone.
            let workspace = unsafe { File::from_raw_fd(WORKSPACE_FD) };
            let (size, sha256) = capture(&request, credential_ids(), &workspace, &mut destination)?;
            Ok(Report::Staged { size, sha256 })
        }
        Job::Source(request) => {
            let capture = source::capture(&request, credential_ids(), &mut destination)?;
            Ok(Report::Captured(Box::new(capture)))
        }
        Job::Receive(request) => receive::run(&request, destination),
        Job::Op(request) => {
            credentials_match(user, credential_ids())?;
            // SAFETY: descriptor 3 is the root-opened directory supplied exclusively to this helper.
            let dir = unsafe { File::from_raw_fd(WORKSPACE_FD) };
            let live = budget(budget_ms);
            run_dir_op(&dir, user, &request.op, &mut destination, live).map(Report::Json)
        }
    }
}

/// Copy the regular file `request.path` beneath `workspace` into `destination`.
fn capture(
    request: &Request,
    ids: [(u32, u32); 3],
    workspace: &File,
    destination: &mut File,
) -> io::Result<(u64, String)> {
    credentials_match(request.user, ids)?;
    let relative = selector("", &request.path)?;
    let live = budget(request.budget_ms.min(FILE_BUDGET_MS));
    stage_file_from_dir(workspace, &relative, request.limit, destination, live)
}

#[cfg(test)]
fn copy(
    source: &File,
    expected: &std::fs::Metadata,
    destination: &mut File,
    live: impl Fn() -> io::Result<()>,
) -> io::Result<(u64, String)> {
    checklist_cli_capture::evidence_workspace::copy_verified(source, expected, destination, live)
}

fn access() -> io::Error {
    refused("FILE_ACCESS_REQUIRED")
}

mod memory;
mod source;
mod wait;

#[cfg(test)]
pub(crate) use source::SOURCE_TEST_LOCK;
pub(crate) use source::{SourceRequest, invoke_source, reserve_source};

#[cfg(test)]
mod root_tests;
#[cfg(test)]
mod tests;
