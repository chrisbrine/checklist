//! Confined host Git execution for source capture.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod sandbox;
#[cfg(target_os = "linux")]
mod wait;

#[cfg(target_os = "linux")]
use linux::PlatformGit;
#[cfg(target_os = "windows")]
use windows::PlatformGit;

use super::paths::refused;
#[cfg(test)]
pub(super) use checklist_client::transport::git_exec::bounded_git_read as bounded_read;
pub(super) use checklist_client::transport::git_exec::{
    GitOutput as Output, collect_git_output as collect_output, contains_ref_line, parse_commit_oid,
};
use std::{fs::File, io, path::Path};

#[cfg(target_os = "windows")]
mod windows {
    use super::{Output, collect_output};
    use crate::source_capture::paths::refused;
    use checklist_client::transport::win32::git::{PinnedGit, wait_for_git};
    use std::{fs::File, io, path::Path};

    pub(super) struct PlatformGit(PinnedGit);

    impl PlatformGit {
        pub(super) fn select() -> io::Result<Self> { PinnedGit::select().map(Self) }
        pub(super) fn host() -> io::Result<Self> { Self::select() }
        pub(super) fn path(&self) -> &Path { self.0.path() }
        pub(super) fn execute(&self, root: &File, args: &[&str], literal: bool) -> io::Result<Output> {
            let output = collect_output(self.0.spawn(root, args, literal)?, args, wait_for_git)?;
            output.status.code().is_some().then_some(output).ok_or_else(|| refused("SOURCE_GIT_FAILED"))
        }
    }
}

pub(super) struct Git(PlatformGit);

impl Git {
    pub(super) fn select() -> io::Result<Self> { PlatformGit::select().map(Self) }
    pub(super) fn host() -> io::Result<Self> { PlatformGit::host().map(Self) }
    pub(super) fn path(&self) -> &Path { self.0.path() }
    pub(super) fn run(&self, root: &File, args: &[&str]) -> io::Result<Vec<u8>> {
        self.run_checked(root, args, false)
    }
    pub(super) fn run_literal(&self, root: &File, args: &[&str]) -> io::Result<Vec<u8>> {
        self.run_checked(root, args, true)
    }

    fn run_checked(&self, root: &File, args: &[&str], literal: bool) -> io::Result<Vec<u8>> {
        let output = self.0.execute(root, args, literal)?;
        if !output.status.success() || output.warned {
            return Err(refused("SOURCE_GIT_FAILED"));
        }
        Ok(output.stdout)
    }

    pub(super) fn has_index_entry(&self, root: &File, path: &str) -> io::Result<bool> {
        let spec = format!(":0:{path}");
        let out = self.0.execute(root, &["rev-parse", "--verify", "--quiet", &spec], false)?;
        if out.status.success() && !out.warned {
            return Ok(true);
        }
        if out.status.code() == Some(1) && out.stdout.is_empty() && !out.warned {
            return Ok(false);
        }
        Err(refused("SOURCE_GIT_FAILED"))
    }

    pub(super) fn head(&self, root: &File) -> io::Result<Option<String>> {
        let head = self.0.execute(
            root,
            &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
            false,
        )?;
        if head.status.success() && !head.warned {
            return parse_commit_oid(&head.stdout)
                .map(Some)
                .ok_or_else(|| refused("SOURCE_GIT_FAILED"));
        } else if head.status.code() == Some(1)
            && head.stdout.is_empty()
            && !head.warned
            && self.unborn_head(root)?
        {
            return Ok(None);
        }
        Err(refused("SOURCE_GIT_FAILED"))
    }

    fn unborn_head(&self, root: &File) -> io::Result<bool> {
        let symbolic = self.run(root, &["symbolic-ref", "-q", "HEAD"])?;
        let reference = std::str::from_utf8(&symbolic)
            .map_err(|_| refused("SOURCE_GIT_FAILED"))?
            .trim_end();
        if !reference.starts_with("refs/heads/") {
            return Ok(false);
        }
        let refs = self.run(root, &["for-each-ref", "--format=%(refname)", reference])?;
        Ok(!contains_ref_line(&refs, reference))
    }
}
