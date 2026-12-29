//! Shared Git invocation constants and bounded output collection for source capture.

use checklist_domain::source_capture::{
    MAX_GIT_STDERR_BYTES, MAX_GIT_STDOUT_BYTES, SourceLimitDetails, limit_error,
};
use std::{
    io::{self, Read},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
};

pub struct GitOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub warned: bool,
}

/// Apply the shared read-only Git environment, configuration flags, and stdio pipes.
pub fn configure_git_command(
    command: &mut Command,
    args: &[&str],
    literal_pathspecs: bool,
    null_device: &str,
    extra_args: &[&str],
) {
    command
        .envs([
            ("LC_ALL", "C"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", null_device),
            ("GIT_OPTIONAL_LOCKS", "0"),
            ("GIT_NO_LAZY_FETCH", "1"),
        ])
        .args([
            "--no-replace-objects",
            "--git-dir=.git",
            "--work-tree=.",
            "-c",
            "core.fsmonitor=false",
            "-c",
            &format!("core.hooksPath={null_device}"),
            "-c",
            "core.untrackedCache=false",
        ])
        .args(extra_args);
    if literal_pathspecs {
        command.arg("--literal-pathspecs");
    }
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
}

pub fn collect_git_output(
    mut child: Child,
    args: &[&str],
    wait: impl FnOnce(&mut Child) -> io::Result<ExitStatus>,
) -> io::Result<GitOutput> {
    let subcommand = args.first().copied().unwrap_or("git");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let failed = || io::Error::new(io::ErrorKind::InvalidData, "SOURCE_GIT_FAILED");
    thread::scope(|scope| {
        let stdout = scope.spawn(|| {
            bounded_git_read(stdout, MAX_GIT_STDOUT_BYTES, "git_stdout_bytes", subcommand)
        });
        let stderr = scope.spawn(|| {
            bounded_git_read(stderr, MAX_GIT_STDERR_BYTES, "git_stderr_bytes", subcommand)
        });
        let status = wait(&mut child);
        let stdout = stdout.join().map_err(|_| failed())??;
        let stderr = stderr.join().map_err(|_| failed())??;
        let status = status?;
        Ok(GitOutput {
            status,
            stdout,
            warned: !stderr.is_empty(),
        })
    })
}

pub fn bounded_git_read(
    reader: impl Read,
    limit: usize,
    dimension: &'static str,
    command: &str,
) -> io::Result<Vec<u8>> {
    let mut result = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut result)?;
    if result.len() > limit {
        return Err(limit_error(SourceLimitDetails::git_output(
            dimension,
            result.len() as u64,
            limit as u64,
            command,
        )));
    }
    Ok(result)
}

pub fn parse_commit_oid(stdout: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(stdout).ok()?.trim_end();
    let valid = matches!(text.len(), 40 | 64)
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'));
    valid.then(|| text.to_owned())
}

pub fn contains_ref_line(refs: &[u8], reference: &str) -> bool {
    refs.split(|byte| *byte == b'\n').any(|name| {
        let line = name.strip_suffix(b"\r").unwrap_or(name);
        line == reference.as_bytes()
    })
}
