//! Stage one file of a container workspace for `attachment_add` and `project_icon_import`.
//!
//! The root host opens the provider's approved workspace inside the container root
//! (`/proc/<provider pid>/root`, `RESOLVE_IN_ROOT`, no symlink or magic link) and pins the
//! provider's start time around that open. It then runs the release binary again as the
//! hidden helper `container-workspace-stage` and gives it only that directory descriptor
//! and an unnamed output file. The helper drops to the provider's real user and group
//! before it reads any container file, so the kernel checks every read as that user and
//! never as root. The helper opens the selector beneath the workspace descriptor
//! (`RESOLVE_BENEATH`, no symlink or magic link) and copies one regular file with one link.
//!
//! For `work_source_capture` the helper gets the workspace's host path instead (see
//! `host_path`), runs in an empty network namespace and captures it with host Git.

#[cfg(target_os = "linux")]
mod helper;
#[cfg(target_os = "linux")]
mod host_path;
#[cfg(target_os = "linux")]
mod mount_path;
#[cfg(target_os = "linux")]
mod stager;

#[cfg(target_os = "linux")]
pub use helper::run;
#[cfg(target_os = "linux")]
pub(crate) use stager::Stager;

use std::io;

/// The hidden subcommand that runs the staging helper.
pub const SUBCOMMAND: &str = "container-workspace-stage";

/// The selector relative to the workspace root `workspace` (a container path). An
/// absolute `path` must be inside `workspace`. Empty, `.`, `..` and `.git` parts, control
/// characters, backslashes and colons are refused, as for the native workspace stager.
pub(crate) fn selector(workspace: &str, path: &str) -> io::Result<String> {
    let relative = if path.starts_with('/') {
        path.strip_prefix(workspace.trim_end_matches('/'))
            .and_then(|rest| rest.strip_prefix('/'))
            .ok_or_else(|| refused("SOURCE_PATH_OUTSIDE_SCOPE"))?
    } else {
        path
    };
    if relative.is_empty()
        || relative.len() > 1024
        || relative.contains(['\\', ':'])
        || relative.chars().any(char::is_control)
        || relative
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
    {
        return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    Ok(relative.to_owned())
}

/// The helper's real, effective and saved user and group IDs must all be `user`, and
/// `user` must not be root.
pub(crate) fn credentials_match(user: (u32, u32), ids: [(u32, u32); 3]) -> io::Result<()> {
    if user.0 == 0 || user.1 == 0 || ids != [user; 3] {
        return Err(refused("FILE_ACCESS_REQUIRED"));
    }
    Ok(())
}

/// After the drop to the provider's user, the permitted, effective and ambient capability
/// sets in `status` (the text of `/proc/self/status`) must each appear once and be empty,
/// and the supplementary groups must be exactly `[gid]`. The bounding set may stay.
pub(crate) fn dropped_cleanly(status: &str, groups: &[u32], gid: u32) -> io::Result<()> {
    let empty = |name: &str| {
        let values: Vec<_> = status
            .lines()
            .filter_map(|line| line.strip_prefix(name))
            .map(|value| u64::from_str_radix(value.trim(), 16))
            .collect();
        values == [Ok(0)]
    };
    if !["CapPrm:", "CapEff:", "CapAmb:"].into_iter().all(empty) || groups != [gid] {
        return Err(refused("FILE_ACCESS_REQUIRED"));
    }
    Ok(())
}

fn refused(code: &'static str) -> io::Error {
    io::Error::other(code)
}

#[cfg(test)]
mod tests;
