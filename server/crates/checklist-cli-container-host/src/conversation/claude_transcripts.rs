//! No-follow transcript access for the container host.

use checklist_cli_container_relay::claude_transcripts::TranscriptAccess;
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub(super) struct ClaudeFiles;

impl TranscriptAccess for ClaudeFiles {
    type Directory = Subagents;

    fn subagents(&self, project: &Path, name: &OsStr) -> io::Result<Option<Self::Directory>> {
        Subagents::open(project, name)
    }

    fn open(&self, path: &Path) -> Option<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .ok()
    }
}

impl AsRef<Path> for Subagents {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

pub(super) struct Subagents {
    path: PathBuf,
    #[cfg(target_os = "linux")]
    _pin: std::os::fd::OwnedFd,
}

impl Subagents {
    fn open(project: &Path, name: &OsStr) -> io::Result<Option<Self>> {
        let root = project.join(name);
        if !is_directory(&root)? {
            return Ok(None);
        }
        #[cfg(target_os = "linux")]
        let root_pin =
            crate::contained::open_dir(project, name.to_str().ok_or(io::ErrorKind::InvalidData)?)?;
        #[cfg(target_os = "linux")]
        let root = crate::contained::descriptor_path(&root_pin);

        let path = root.join("subagents");
        if !is_directory(&path)? {
            return Ok(None);
        }
        #[cfg(target_os = "linux")]
        {
            let pin = crate::contained::open_dir(&root, "subagents")?;
            Ok(Some(Self {
                path: crate::contained::descriptor_path(&pin),
                _pin: pin,
            }))
        }
        #[cfg(not(target_os = "linux"))]
        Ok(Some(Self { path }))
    }
}

fn is_directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.is_dir()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}
