//! Windows pinned Git discovery, sanitized command builder, and bounded wait.

use super::fs::{self as win_fs, WinFileInfo};
use crate::process::wait_child_bounded;
use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    time::{Duration, Instant},
};

const GIT_TIME: Duration = Duration::from_secs(60);

pub struct PinnedGit {
    path: PathBuf,
    info: WinFileInfo,
}

impl PinnedGit {
    pub fn select() -> io::Result<Self> {
        for candidate in candidate_paths() {
            if let Ok(git) = Self::pin(&candidate) {
                return Ok(git);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "SOURCE_GIT_UNAVAILABLE",
        ))
    }

    fn pin(candidate: &Path) -> io::Result<Self> {
        let canon = fs::canonicalize(candidate)?;
        let (_file, info) = win_fs::open_for_read_checked(&canon)?;
        if !info.is_regular_file() || info.links != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "SOURCE_GIT_UNTRUSTED",
            ));
        }
        Ok(Self {
            path: win_fs::strip_verbatim(&canon),
            info,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn spawn(&self, root: &File, args: &[&str], literal_pathspecs: bool) -> io::Result<Child> {
        let untrusted = || io::Error::new(io::ErrorKind::InvalidData, "SOURCE_GIT_UNTRUSTED");
        let (_exe, current) = win_fs::open_for_read_checked(&self.path).map_err(|_| untrusted())?;
        if !current.is_regular_file() || current.links != 1 || current != self.info {
            return Err(untrusted());
        }
        let root_dir = win_fs::strip_verbatim(&win_fs::final_path(root)?);
        let mut command = Command::new(&self.path);
        command.current_dir(&root_dir).env_clear();
        for key in ["SYSTEMROOT", "WINDIR", "COMSPEC", "TEMP", "TMP"] {
            if let Some(value) = env::var_os(key) {
                command.env(key, value);
            }
        }
        if let Some(path_env) = sanitized_path(&self.path) {
            command.env("PATH", path_env);
        }
        command.env("GIT_TERMINAL_PROMPT", "0");
        crate::git_exec::configure_git_command(
            &mut command,
            args,
            literal_pathspecs,
            "NUL",
            &["-c", "safe.directory=*"],
        );
        command
            .spawn()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "SOURCE_GIT_UNAVAILABLE"))
    }
}

pub fn wait_for_git(child: &mut Child) -> io::Result<ExitStatus> {
    let deadline = Instant::now() + GIT_TIME;
    wait_child_bounded(child, deadline)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "SOURCE_GIT_FAILED"))
}

fn sanitized_path(git_exe: &Path) -> Option<OsString> {
    let mut dirs = Vec::new();
    if let Some(parent) = git_exe.parent() {
        dirs.push(parent.to_path_buf());
    }
    if let Some(sys) = env::var_os("SYSTEMROOT") {
        dirs.push(PathBuf::from(sys).join("System32"));
    }
    env::join_paths(dirs).ok()
}

fn candidate_paths() -> Vec<PathBuf> {
    let mut list = Vec::new();
    for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(base) = env::var_os(env_key) {
            let root = PathBuf::from(base).join("Git");
            list.push(root.join("cmd").join("git.exe"));
            list.push(root.join("mingw64").join("bin").join("git.exe"));
        }
    }
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        let tools = PathBuf::from(local).join("Fleet").join("Tools");
        if let Ok(entries) = fs::read_dir(&tools) {
            let mut git_dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("git-"))
                })
                .collect();
            git_dirs.sort();
            git_dirs.reverse();
            for dir in git_dirs {
                list.push(dir.join("cmd").join("git.exe"));
            }
        }
    }
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            list.push(dir.join("git.exe"));
        }
    }
    list
}
