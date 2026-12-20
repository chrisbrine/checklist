//! Process executable identity computed once at server startup and cached for reads.
use std::{
    fs::File,
    io::{ErrorKind, Read},
    sync::OnceLock,
};

const PROC_SELF_EXE: &str = "/proc/self/exe";
const PROC_SELF_DIR: &str = "/proc/self";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecutableSource {
    ProcSelfExe,
    CurrentExeFallback { reason: &'static str },
    Unavailable { reason: &'static str },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub executable_sha256: Option<String>,
    pub started_at: String,
    pub executable_source: ExecutableSource,
}

impl ProcessIdentity {
    pub fn fallback_reason(&self) -> Option<&'static str> {
        match &self.executable_source {
            ExecutableSource::ProcSelfExe => None,
            ExecutableSource::CurrentExeFallback { reason }
            | ExecutableSource::Unavailable { reason } => Some(*reason),
        }
    }
}

pub(super) struct ProcessIdentityCache(OnceLock<ProcessIdentity>);

impl ProcessIdentityCache {
    pub(super) const fn new() -> Self {
        Self(OnceLock::new())
    }

    pub(super) fn init_with(&self, resolver: impl FnOnce() -> ProcessIdentity) -> &ProcessIdentity {
        self.0.get_or_init(resolver)
    }

    pub(super) fn get(&self) -> Option<&ProcessIdentity> {
        self.0.get()
    }
}

static PROCESS_IDENTITY: ProcessIdentityCache = ProcessIdentityCache::new();

/// Compute and cache the running process executable SHA-256 and start time once at startup.
pub fn init_process_identity() -> &'static ProcessIdentity {
    PROCESS_IDENTITY.init_with(compute_process_identity)
}

/// Read the startup-cached process identity without hashing or touching the database.
/// Returns `None` if neither server startup nor `IdentityService::new` initialized the cache.
pub(super) fn cached_process_identity() -> Option<&'static ProcessIdentity> {
    PROCESS_IDENTITY.get()
}

fn compute_process_identity() -> ProcessIdentity {
    compute_process_identity_with(
        || File::open(PROC_SELF_EXE),
        || std::env::current_exe().and_then(File::open),
        process_started_at,
    )
}

fn compute_process_identity_with<R1, R2>(
    open_proc_self_exe: impl FnOnce() -> std::io::Result<R1>,
    open_current_exe: impl FnOnce() -> std::io::Result<R2>,
    read_started_at: impl FnOnce() -> String,
) -> ProcessIdentity
where
    R1: Read,
    R2: Read,
{
    let (executable_sha256, executable_source) =
        resolve_executable_digest(open_proc_self_exe, open_current_exe);
    ProcessIdentity {
        executable_sha256,
        started_at: read_started_at(),
        executable_source,
    }
}

fn resolve_executable_digest<R1, R2>(
    open_proc_self_exe: impl FnOnce() -> std::io::Result<R1>,
    open_current_exe: impl FnOnce() -> std::io::Result<R2>,
) -> (Option<String>, ExecutableSource)
where
    R1: Read,
    R2: Read,
{
    let proc_reason = match open_proc_self_exe().and_then(hash_reader) {
        Ok(digest) => return (Some(digest), ExecutableSource::ProcSelfExe),
        Err(error) => proc_fallback_reason(error.kind()),
    };
    match open_current_exe().and_then(hash_reader) {
        Ok(digest) => (
            Some(digest),
            ExecutableSource::CurrentExeFallback {
                reason: proc_reason,
            },
        ),
        Err(_) => (
            None,
            ExecutableSource::Unavailable {
                reason: proc_reason,
            },
        ),
    }
}

fn proc_fallback_reason(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::NotFound => "proc_self_exe_not_found",
        ErrorKind::PermissionDenied => "proc_self_exe_permission_denied",
        ErrorKind::Unsupported => "proc_self_exe_unsupported",
        _ => "proc_self_exe_io_error",
    }
}

fn hash_reader(mut reader: impl Read) -> std::io::Result<String> {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = [0u8; 65_536];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    Ok(ctx
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn process_started_at() -> String {
    std::fs::metadata(PROC_SELF_DIR)
        .and_then(|m| m.modified())
        .map(time::OffsetDateTime::from)
        .unwrap_or_else(|_| time::OffsetDateTime::now_utc())
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
