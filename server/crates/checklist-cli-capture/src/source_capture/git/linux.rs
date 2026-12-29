//! Linux Landlock-confined Git execution with fd-pinned `fchdir` and `pidfd` waiting.

use super::{
    Output, collect_output,
    sandbox::{self, Sandbox, bind_to_parent},
    wait::wait_for_git,
};
use crate::source_capture::paths::{Observation, refused, trusted_node};
use std::{
    fs::{self, File},
    io,
    os::{
        fd::AsRawFd,
        unix::{fs::MetadataExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::Command,
};

const CANDIDATES: &[&str] = &["/opt/homebrew/bin/git", "/usr/local/bin/git", HOST_GIT];
const HOST_GIT: &str = "/usr/bin/git";

pub(super) struct PlatformGit {
    path: PathBuf,
    owner: u32,
    observation: Observation,
}

impl PlatformGit {
    pub(super) fn select() -> io::Result<Self> {
        // SAFETY: geteuid has no preconditions.
        let owner = unsafe { libc::geteuid() };
        for candidate in CANDIDATES {
            if let Ok(git) = Self::pin(candidate, owner) {
                return Ok(git);
            }
        }
        Err(refused("SOURCE_GIT_UNAVAILABLE"))
    }

    pub(super) fn host() -> io::Result<Self> {
        sandbox::abi().map_err(|_| refused("SOURCE_GIT_CONFINEMENT_UNAVAILABLE"))?;
        Self::pin(HOST_GIT, 0).map_err(|_| refused("SOURCE_GIT_UNAVAILABLE"))
    }

    fn pin(candidate: &str, owner: u32) -> io::Result<Self> {
        let (path, file) = trusted(Path::new(candidate), owner)?;
        Ok(Self {
            path,
            owner,
            observation: Observation::from(&file.metadata()?),
        })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn execute(
        &self,
        root: &File,
        args: &[&str],
        literal_pathspecs: bool,
    ) -> io::Result<Output> {
        let (resolved, executable) =
            trusted(&self.path, self.owner).map_err(|_| refused("SOURCE_GIT_UNTRUSTED"))?;
        if resolved != self.path || Observation::from(&executable.metadata()?) != self.observation {
            return Err(refused("SOURCE_GIT_UNTRUSTED"));
        }

        let sandbox = Sandbox::new(root, &executable)?;
        let child = self
            .command(root, args, literal_pathspecs, sandbox)
            .spawn()
            .map_err(|error| confinement("launch", error))?;
        let output = collect_output(child, args, wait_for_git)?;
        if output.status.code().is_none() {
            return Err(refused("SOURCE_GIT_CONFINED"));
        }
        Ok(output)
    }

    fn command(
        &self,
        root: &File,
        args: &[&str],
        literal_pathspecs: bool,
        sandbox: Sandbox,
    ) -> Command {
        let root_fd = root.as_raw_fd();
        // SAFETY: getpid has no preconditions.
        let parent = unsafe { libc::getpid() };
        let mut command = Command::new(&self.path);
        command.env_clear();
        checklist_client::transport::git_exec::configure_git_command(
            &mut command,
            args,
            literal_pathspecs,
            "/dev/null",
            &[],
        );
        // SAFETY: the callback only invokes prctl, getppid, fchdir and the Landlock syscall.
        unsafe {
            command.pre_exec(move || {
                bind_to_parent(parent)?;
                if libc::fchdir(root_fd) < 0 {
                    return Err(io::Error::last_os_error());
                }
                sandbox.restrict()
            });
        }

        command
    }
}

pub(super) fn confinement(stage: &str, error: io::Error) -> io::Error {
    io::Error::new(
        error.kind(),
        format!("SOURCE_GIT_CONFINEMENT_UNAVAILABLE ({stage}: {error})"),
    )
}

pub(super) fn trusted(candidate: &Path, owner: u32) -> io::Result<(PathBuf, File)> {
    let mut path = candidate.to_owned();
    for _ in 0..32 {
        match inspect_git_path(&path, owner)? {
            Candidate::Executable(path, file) => return Ok((path, file)),
            Candidate::Redirect(next) => path = next,
        }
    }
    Err(refused("SOURCE_GIT_UNTRUSTED"))
}

enum Candidate {
    Executable(PathBuf, File),
    Redirect(PathBuf),
}

fn inspect_git_path(path: &Path, owner: u32) -> io::Result<Candidate> {
    let mut ancestor = PathBuf::from("/");
    let mut parts = path.components().skip(1).peekable();
    while let Some(component) = parts.next() {
        ancestor.push(component);
        let meta = fs::symlink_metadata(&ancestor)?;
        if meta.uid() != 0 && meta.uid() != owner {
            return Err(refused("SOURCE_GIT_UNTRUSTED"));
        }
        if meta.is_symlink() {
            let target = fs::read_link(&ancestor)?;
            ancestor.pop();
            ancestor.push(target);
            ancestor.extend(parts);
            return Ok(Candidate::Redirect(normalize_absolute(&ancestor)?));
        }
        if meta.mode() & 0o022 != 0 {
            return Err(refused("SOURCE_GIT_UNTRUSTED"));
        }
        if parts.peek().is_none() {
            return executable(ancestor, owner, meta.mode());
        }
        if !meta.is_dir() {
            break;
        }
    }
    Err(refused("SOURCE_GIT_UNTRUSTED"))
}

fn executable(path: PathBuf, owner: u32, mode: u32) -> io::Result<Candidate> {
    let file = trusted_node(&path, owner, libc::O_NONBLOCK)?;
    if file.metadata()?.is_file() && mode & 0o111 != 0 {
        return Ok(Candidate::Executable(path, file));
    }
    Err(refused("SOURCE_GIT_UNTRUSTED"))
}

fn normalize_absolute(path: &Path) -> io::Result<PathBuf> {
    use std::path::Component;
    let mut result = PathBuf::from("/");
    for part in path.components() {
        match part {
            Component::ParentDir if result.pop() => {}
            Component::ParentDir => return Err(refused("SOURCE_GIT_UNTRUSTED")),
            Component::Normal(segment) => result.push(segment),
            _ => {}
        }
    }
    Ok(result)
}
