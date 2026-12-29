use super::paths::{Observation, open_root, refused, relative};
use checklist_client::commands::{BrokerBinding, Digest};
use std::{
    fs::File,
    io::{self, Seek},
    path::{Path, PathBuf},
};

pub struct BoundWorkspace {
    path: PathBuf,
    pub(super) descriptor: File,
    pin: (u64, u64),
}

impl BoundWorkspace {
    /// Call in the trusted host after 6A verifies the process and channel and
    /// obtains the canonical workspace from the provider's launch observation.
    pub fn from_observed_root(path: &Path, binding: &BrokerBinding) -> io::Result<Self> {
        binding.validate().map_err(|_| refused("ROOT_MISMATCH"))?;
        if path.parent().is_none()
            || !allowed_binding_scope(&binding.provider, &binding.binding_scope)
        {
            return Err(refused("ROOT_MISMATCH"));
        }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        let descriptor = super::paths::open_git_root(path)?;
        #[cfg(target_os = "macos")]
        let descriptor = open_root(path)?;
        let pin = identity(&descriptor)?;
        let tuple = (
            "checklist-cli-workspace-v1",
            &binding.root_ref,
            pin.0.to_string(),
            pin.1.to_string(),
        );
        if Digest::hash(&serde_jcs::to_vec(&tuple).map_err(io::Error::other)?)
            != binding.root_fingerprint
        {
            return Err(refused("ROOT_MISMATCH"));
        }
        Ok(Self {
            path: path.into(),
            descriptor,
            pin,
        })
    }

    /// Call in an unprivileged staging helper after its trusted parent proved
    /// that `path` is the admitted workspace with this (device, inode) pin.
    /// The parent owns the binding check; this checks only the path and pin.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub fn from_pinned_root(path: &Path, pin: (u64, u64)) -> io::Result<Self> {
        if path.parent().is_none() {
            return Err(refused("ROOT_MISMATCH"));
        }
        let descriptor = super::paths::open_git_root(path)?;
        if identity(&descriptor)? != pin {
            return Err(refused("ROOT_MISMATCH"));
        }
        Ok(Self {
            path: path.into(),
            descriptor,
            pin,
        })
    }

    /// Confirm that the observed path still resolves to the pinned workspace root.
    pub fn verify(&self) -> io::Result<()> {
        if identity(&open_root(&self.path)?)? != self.pin {
            return Err(refused("ROOT_MISMATCH"));
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub fn matches_identity(&self, device: u64, inode: u64) -> bool {
        self.pin == (device, inode)
    }

    pub fn stage_file(
        &self,
        path: &str,
        limit: u64,
        enter: impl FnOnce() -> io::Result<()>,
        live: impl Fn() -> io::Result<()>,
    ) -> io::Result<(File, u64, String)> {
        let relative = self.relative_selector(path)?;
        let mut file = unnamed_stage()?;
        enter()?;
        let (size, checksum) = self.copy_stage(&relative, limit, &mut file, live)?;
        file.rewind()?;
        Ok((file, size, checksum))
    }

    /// Open the anonymous output before giving it to the unprivileged staging process.
    #[cfg(target_os = "macos")]
    pub fn staging_output() -> io::Result<File> {
        unnamed_stage()
    }

    #[cfg(target_os = "macos")]
    pub fn write_stage(
        &self,
        path: &str,
        limit: u64,
        output: &mut File,
        live: impl Fn() -> io::Result<()>,
    ) -> io::Result<(u64, String)> {
        self.copy_stage(&self.relative_selector(path)?, limit, output, live)
    }

    fn relative_selector(&self, path: &str) -> io::Result<String> {
        let parsed = Path::new(path);
        let stripped = if parsed.is_absolute() {
            parsed
                .strip_prefix(&self.path)
                .map_err(|_| refused("SOURCE_PATH_OUTSIDE_SCOPE"))?
        } else {
            parsed
        };
        let raw = stripped
            .to_str()
            .ok_or_else(|| refused("SOURCE_PATH_OUTSIDE_SCOPE"))?;
        let normalized = if cfg!(windows) && parsed.is_absolute() {
            raw.replace('\\', "/")
        } else {
            raw.to_owned()
        };
        relative(&normalized)?;
        Ok(normalized)
    }

    fn copy_stage(
        &self,
        relative: &str,
        limit: u64,
        output: &mut File,
        live: impl Fn() -> io::Result<()>,
    ) -> io::Result<(u64, String)> {
        live()?;
        self.verify()?;
        let copy = super::paths::copy_file(&self.descriptor, relative, output, limit, &live)?;
        self.verify()?;
        live()?;
        Ok(copy)
    }
}

#[cfg(target_os = "linux")]
pub(super) fn unnamed_stage() -> io::Result<File> {
    use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};
    OpenOptions::new()
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_TMPFILE | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/tmp")
}

#[cfg(target_os = "macos")]
pub(super) fn unnamed_stage() -> io::Result<File> {
    use std::os::fd::FromRawFd;

    unsafe extern "C" {
        fn mkostemp(template: *mut libc::c_char, flags: libc::c_int) -> libc::c_int;
    }
    let mut template = *b"/private/tmp/checklist-stage.XXXXXXXX\0";
    // SAFETY: the writable template is NUL-terminated and mkostemp changes only its X characters.
    let fd = unsafe { mkostemp(template.as_mut_ptr().cast(), libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: mkostemp returned an owned mode-0600 descriptor and the resulting name is terminated.
    let file = unsafe { File::from_raw_fd(fd) };
    // SAFETY: the stack buffer holds the name just created by mkostemp.
    if unsafe { libc::unlink(template.as_ptr().cast()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

#[cfg(target_os = "windows")]
pub(super) fn unnamed_stage() -> io::Result<File> {
    crate::evidence_ops::unnamed_tmpfile()
}

fn allowed_binding_scope(provider: &str, scope: &str) -> bool {
    let pair = (provider, scope);
    let mac = cfg!(target_os = "macos")
        && matches!(
            pair,
            ("codex", "codex_mac") | ("claude", "claude_mac") | ("gemini", "gemini_mac")
        );
    let win = cfg!(target_os = "windows")
        && matches!(
            pair,
            ("codex", "codex_windows") | ("claude", "claude_windows") | ("gemini", "gemini_windows")
        );
    mac || win
        || matches!(
            pair,
            ("codex", "codex_cli" | "codex_desktop") | ("claude", "claude_cli" | "claude_desktop")
        )
}

pub(super) fn identity(directory: &File) -> io::Result<(u64, u64)> {
    let observation = Observation::from_file(directory)?;
    Ok((observation.device, observation.inode))
}

#[cfg(test)]
mod tests;
