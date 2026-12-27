//! Unprivileged workspace hashing helper (`checklist mac-file-proof-hash`).
//!
//! Runs strictly dropped to `account = (uid, gid)` with zero access to
//! `/Library/ChecklistMachine/attestor.pkcs8`. Performs workspace root pinning,
//! containment traversal, and hashing under kernel POSIX DAC enforcement, then
//! returns only path-free metadata `(kind, name, size, sha256)` to the root
//! supervisor for `owner_workspace` signing.

use crate::{
    EntryKind, HashLimits, HashedEntry, ProofError, hash_workspace_entry,
    wire::{MAX_WIRE_FRAME_BYTES, WireError},
};
use checklist_domain::identity::Digest;
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const SUBCOMMAND: &str = "mac-file-proof-hash";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelperHashRequest {
    pub account: (u32, u32),
    pub workspace_root: PathBuf,
    pub root_ref: Uuid,
    pub root_fingerprint: Digest,
    pub target_path: String,
    pub kind: EntryKind,
    pub limits: HashLimits,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum HelperHashReply {
    Ok { entry: HashedEntry },
    Err(WireError),
}

pub fn run() -> io::Result<()> {
    let bytes = read_bounded(io::stdin(), MAX_WIRE_FRAME_BYTES)?;
    let reply = match serde_json::from_slice::<HelperHashRequest>(&bytes) {
        Ok(req) => execute_request(&req, current_credentials()),
        Err(_) => HelperHashReply::Err(WireError::from(ProofError::InvalidRequest(
            "malformed file proof helper request",
        ))),
    };
    let encoded = serde_json::to_vec(&reply).map_err(|_| io::Error::other("encode error"))?;
    if encoded.len() > MAX_WIRE_FRAME_BYTES {
        return Err(io::Error::other("helper reply exceeds size limit"));
    }
    let mut out = io::stdout().lock();
    out.write_all(&encoded)?;
    out.flush()
}

pub fn execute_request(req: &HelperHashRequest, ids: [(u32, u32); 2]) -> HelperHashReply {
    match verify_and_hash(req, ids) {
        Ok(entry) => HelperHashReply::Ok { entry },
        Err(error) => HelperHashReply::Err(WireError::from(error)),
    }
}

pub fn decode_reply(bytes: &[u8]) -> Result<HashedEntry, ProofError> {
    if bytes.is_empty() || bytes.len() > MAX_WIRE_FRAME_BYTES {
        return Err(ProofError::Signing);
    }
    let reply: HelperHashReply = serde_json::from_slice(bytes).map_err(|_| ProofError::Signing)?;
    match reply {
        HelperHashReply::Ok { entry } => Ok(entry),
        HelperHashReply::Err(err) => Err(ProofError::from_code(&err.code)),
    }
}

fn verify_and_hash(
    req: &HelperHashRequest,
    ids: [(u32, u32); 2],
) -> Result<HashedEntry, ProofError> {
    let (uid, gid) = req.account;
    if uid == 0 || gid == 0 || ids != [req.account, req.account] {
        return Err(ProofError::OutsideWorkspace);
    }
    hash_workspace_entry(
        &req.workspace_root,
        Path::new(&req.target_path),
        req.root_ref,
        req.root_fingerprint,
        req.kind,
        req.limits,
    )
}

fn current_credentials() -> [(u32, u32); 2] {
    // SAFETY: POSIX credential getters are thread-safe and inspect only this process.
    unsafe {
        [
            (libc::getuid(), libc::getgid()),
            (libc::geteuid(), libc::getegid()),
        ]
    }
}

fn read_bounded(reader: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::other("helper frame exceeds limit"));
    }
    Ok(bytes)
}

#[cfg(target_os = "macos")]
pub(crate) fn spawn_unprivileged_hash(
    cli_path: &Path,
    req: &HelperHashRequest,
    budget: std::time::Duration,
) -> Result<HashedEntry, ProofError> {
    use std::{
        os::unix::process::CommandExt,
        process::{Command, Stdio},
        time::Instant,
    };

    let (uid, gid) = req.account;
    if uid == 0 || gid == 0 {
        return Err(ProofError::OutsideWorkspace);
    }
    let encoded = serde_json::to_vec(req).map_err(|_| ProofError::Signing)?;
    if encoded.len() > MAX_WIRE_FRAME_BYTES {
        return Err(ProofError::InvalidRequest("helper request exceeds limit"));
    }
    let mut command = Command::new(cli_path);
    command
        .arg(SUBCOMMAND)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: pre_exec runs only async-signal-safe credential & rlimit syscalls before exec.
    unsafe { command.pre_exec(move || drop_privileges(uid, gid)) };
    let mut child = command.spawn().map_err(|_| ProofError::Signing)?;
    if write_helper_stdin(&mut child, &encoded).is_err() {
        reap_child(&mut child);
        return Err(ProofError::Signing);
    }
    let stdout = child.stdout.take().ok_or(ProofError::Signing)?;
    let reader = std::thread::spawn(move || read_bounded(stdout, MAX_WIRE_FRAME_BYTES));
    wait_child_bounded(&mut child, Instant::now() + budget)?;
    let output = reader
        .join()
        .map_err(|_| ProofError::Signing)?
        .map_err(|_| ProofError::Signing)?;
    decode_reply(&output)
}

#[cfg(target_os = "macos")]
fn write_helper_stdin(child: &mut std::process::Child, encoded: &[u8]) -> io::Result<()> {
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("missing helper stdin"))?;
    stdin.write_all(encoded)?;
    stdin.flush()
}

#[cfg(target_os = "macos")]
fn wait_child_bounded(
    child: &mut std::process::Child,
    deadline: std::time::Instant,
) -> Result<(), ProofError> {
    use std::time::{Duration, Instant};
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => return Err(ProofError::Signing),
            Ok(None) if Instant::now() >= deadline => {
                reap_child(child);
                return Err(ProofError::Changed);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => {
                reap_child(child);
                return Err(ProofError::Signing);
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn reap_child(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(target_os = "macos")]
fn drop_privileges(uid: u32, gid: u32) -> io::Result<()> {
    if uid == 0 || gid == 0 {
        return Err(io::Error::other("refusing root helper account"));
    }
    let limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: calls affect only this newly forked child before exec.
    let ok = unsafe {
        libc::setrlimit(libc::RLIMIT_CORE, &limit) == 0
            && libc::setgroups(1, &gid) == 0
            && libc::setgid(gid) == 0
            && libc::setuid(uid) == 0
    };
    if !ok {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
