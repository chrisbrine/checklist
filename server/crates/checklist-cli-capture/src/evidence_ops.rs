//! Shared host-side staging, privilege-drop, and evidence-workspace dispatch glue.

use std::{
    io::{self, Read},
    time::{Duration, Instant},
};

/// A check that fails with `SOURCE_CAPTURE_TIMEOUT` once the job budget has passed.
pub fn capture_budget(budget_ms: u64) -> impl Fn() -> io::Result<()> {
    let (start, budget) = (Instant::now(), Duration::from_millis(budget_ms));
    move || {
        if start.elapsed() < budget {
            Ok(())
        } else {
            Err(io::Error::other("SOURCE_CAPTURE_TIMEOUT"))
        }
    }
}

/// Read at most `limit` bytes from `reader`, returning `FILE_ACCESS_REQUIRED` if larger.
pub fn read_bounded_frame(reader: impl Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other("FILE_ACCESS_REQUIRED"));
    }
    Ok(bytes)
}

#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(target_os = "linux")]
mod linux {
    use crate::evidence_workspace::{
        EVIDENCE_ROOT_NAME, MAX_INSPECT_RANGE_BYTES, parse_evidence_selector, sanitize_segment,
    };
    use checklist_client::commands::mcp::channel::StagedFile;
    pub use checklist_domain::source_capture::{
        SourceLimitDetails, check_source_selection_limits, extract_limit_details, limit_error,
    };
    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};
    use std::{
        fs::{File, OpenOptions},
        io::{self, Seek},
        os::unix::fs::OpenOptionsExt,
        path::Path,
    };

    pub const LINUX_FRAME_LIMIT: u64 = 64 * 1024;
    pub const LINUX_SOURCE_REPORT_FRAME_LIMIT: u64 = 128 * 1024;
    pub const LINUX_FILE_LIMIT: u64 = 500 * 1024 * 1024;
    const CODES: [&str; 19] = [
        "FILE_ACCESS_REQUIRED", "FILE_TOO_LARGE", "SOURCE_CHANGED", "SOURCE_PATH_OUTSIDE_SCOPE",
        "SCRATCH_EVIDENCE_REFUSED", "INVALID_INPUT", "SOURCE_CAPTURE_TIMEOUT",
        "SOURCE_CAPTURE_HELPER_ABORTED", "ROOT_MISMATCH", "SOURCE_GIT_CONFIGURATION_OUTSIDE_SCOPE",
        "SOURCE_GIT_CONFINED", "SOURCE_GIT_CONFINEMENT_UNAVAILABLE", "SOURCE_GIT_FAILED",
        "SOURCE_GIT_UNAVAILABLE", "SOURCE_GIT_UNTRUSTED", "SOURCE_LIMIT_EXCEEDED",
        "SOURCE_UNSUPPORTED_ENTRY", "SOURCE_ADDITIONAL_FILE_REQUIRED",
        "SOURCE_SCOPE_PATH_NOT_FOUND",
    ];

    #[derive(Clone, Debug, Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    pub struct FileStageRequest {
        pub user: (u32, u32), pub path: String, pub limit: u64, pub budget_ms: u64,
    }

    #[derive(Clone, Debug, Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    pub struct OpRequest { pub user: (u32, u32), pub budget_ms: u64, pub op: Value }

    fn access() -> io::Error { io::Error::other("FILE_ACCESS_REQUIRED") }
    pub fn linux_error_code(error: &io::Error) -> &'static str {
        let value = error.to_string();
        CODES.into_iter().find(|c| *c == value).unwrap_or(CODES[0])
    }
    pub fn known_linux_error(code: &str) -> io::Error {
        io::Error::other(CODES.into_iter().find(|c| *c == code).unwrap_or(CODES[0]))
    }
    pub fn unnamed_tmpfile() -> io::Result<File> {
        OpenOptions::new().read(true).write(true).mode(0o600)
            .custom_flags(libc::O_TMPFILE | libc::O_EXCL | libc::O_CLOEXEC).open("/tmp")
    }

    pub fn prepare_linux_child(
        raw: Option<i32>,
        target_fd: i32,
        isolate: bool,
        on_isolate: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        if isolate {
            on_isolate()?;
            // SAFETY: unshare is async-signal-safe and changes only this child's namespace.
            (unsafe { libc::unshare(libc::CLONE_NEWNET) } == 0)
                .then_some(())
                .ok_or_else(io::Error::last_os_error)?;
        }
        let Some(raw) = raw else {
            return Ok(());
        };
        // SAFETY: both calls are async-signal-safe and change only the child's descriptors.
        let res = unsafe {
            if raw == target_fd { libc::fcntl(raw, libc::F_SETFD, 0) } else { libc::dup2(raw, target_fd) }
        };
        if res < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    pub fn arm_linux_alarm(budget_ms: u64, margin_ms: u64) {
        let alarm = budget_ms + margin_ms;
        // SAFETY: alarm only arms this process's timer across credential drop.
        unsafe { libc::alarm(u32::try_from(alarm.div_ceil(1000)).unwrap_or(u32::MAX)) };
    }

    pub fn drop_privileges_linux(
        (uid, gid): (u32, u32),
        verify: fn(&str, &[libc::gid_t], u32) -> io::Result<()>,
    ) -> io::Result<()> {
        if uid == 0 || gid == 0 {
            return Err(access());
        }
        // SAFETY: the group storage is live; these calls change only this process.
        let changed = unsafe {
            libc::setgroups(1, &gid) == 0 && libc::setgid(gid) == 0
                && libc::setuid(uid) == 0 && libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) == 0
        };
        if !changed {
            return Err(access());
        }
        let status = std::fs::read_to_string("/proc/self/status").map_err(|_| access())?;
        let mut groups: [libc::gid_t; 2] = [0; 2];
        // SAFETY: the buffer holds two group IDs, matching the count argument.
        let count = usize::try_from(unsafe { libc::getgroups(2, groups.as_mut_ptr()) }).map_err(|_| access())?;
        verify(&status, &groups[..count], gid)
    }

    pub fn linux_credential_ids() -> [(u32, u32); 3] {
        let (mut user, mut group) = ([0_u32; 3], [0_u32; 3]);
        let ([r, e, s], [rg, eg, sg]) = (&mut user, &mut group);
        // SAFETY: each pointer names live storage for one ID.
        unsafe {
            libc::getresuid(r, e, s);
            libc::getresgid(rg, eg, sg);
        }
        [0, 1, 2].map(|index| (user[index], group[index]))
    }

    pub fn verify_staged_output(output: &mut StagedFile, size: u64, limit: u64) -> io::Result<()> {
        if size > limit || output.metadata()?.len() != size { return Err(access()); }
        output.rewind()
    }
    pub fn linux_evidence_init_op(task_id: &str, attempt_id: &str) -> Value {
        json!({"kind": "evidence_init", "task_id": task_id, "attempt_id": attempt_id})
    }
    pub fn linux_hash_op(relative: String) -> Value { json!({"kind": "hash", "path": relative}) }

    pub fn linux_stage_evidence_file(
        (task_id, attempt_id): (&str, &str),
        path: &str,
        cap: u64,
        run: impl FnOnce(Value) -> io::Result<(StagedFile, Value)>,
    ) -> io::Result<(StagedFile, u64, String)> {
        let (task, aid) = (sanitize_segment(task_id)?, sanitize_segment(attempt_id)?);
        let base = format!("/tmp/{EVIDENCE_ROOT_NAME}/{task}/{aid}");
        let rel = parse_evidence_selector(
            Path::new(&format!("{base}/evidence")), Path::new(&format!("{base}/scratch")), path,
        )?;
        let op = json!({"kind": "evidence_stage", "task_id": task, "attempt_id": aid, "path": rel, "limit": cap});
        let (file, val) = run(op)?;
        let size = val["size"].as_u64().ok_or_else(access)?;
        let sha256 = val["sha256"].as_str().ok_or_else(access)?.to_owned();
        if size > cap || file.metadata()?.len() != size {
            return Err(access());
        }
        Ok((file, size, sha256))
    }

    pub fn linux_inspect_workspace_file(
        request: &Value,
        resolve: impl FnOnce(&str) -> io::Result<String>,
        run: impl FnOnce(Value) -> io::Result<(StagedFile, Value)>,
    ) -> io::Result<(Option<StagedFile>, Value)> {
        let rel = request["relative_path"].as_str().ok_or_else(|| io::Error::other("INVALID_INPUT"))?;
        let length = request["length"].as_u64().filter(|&l| l <= MAX_INSPECT_RANGE_BYTES)
            .ok_or_else(|| io::Error::other("INVALID_INPUT"))?;
        let mut op = request.clone();
        op["kind"] = Value::from("inspect");
        op["path"] = Value::from(resolve(rel)?);
        let (file, val) = run(op)?;
        if val["status"] != "verified" { return Ok((None, val)); }
        if file.metadata()?.len() != length { return Err(access()); }
        Ok((Some(file), val))
    }
}

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod macos_core;
#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(target_os = "macos")]
pub use macos_core::MacWorkspaceCore;
#[cfg(target_os = "windows")]
pub fn unnamed_tmpfile() -> io::Result<std::fs::File> {
    checklist_client::transport::win32::fs::create_delete_on_close_temp("checklist-evidence")
}
