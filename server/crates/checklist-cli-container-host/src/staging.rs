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
pub(crate) use checklist_cli_native_proof::mount_path;
#[cfg(target_os = "linux")]
mod stager;

#[cfg(target_os = "linux")]
pub use helper::run;
#[cfg(target_os = "linux")]
pub(crate) use stager::Stager;

pub(crate) use checklist_cli_native_proof::staging_proof::{
    credentials_match, dropped_cleanly, selector,
};
use std::io;

/// The hidden subcommand that runs the staging helper.
pub const SUBCOMMAND: &str = "container-workspace-stage";

#[cfg(target_os = "linux")]
fn refused(code: &'static str) -> io::Error {
    io::Error::other(code)
}

#[cfg(test)]
mod tests;
