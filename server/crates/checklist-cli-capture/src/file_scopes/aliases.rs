use super::{RESOLVE, Resolution, compare_entries, path_text, refused, workspace_relative};
use std::{collections::VecDeque, fs::File, io, os::fd::AsRawFd, path::PathBuf};

#[cfg(test)]
mod tests;

const OPEN_LEAF: i32 = libc::O_PATH | libc::O_NOFOLLOW;
const NO_ALIASES: u64 = RESOLVE | libc::RESOLVE_NO_SYMLINKS;
const MAX_SYMLINKS: u8 = 40;

/// Evaluate an alias in the provider's workspace. Both namespaces must open
/// each normalized entry without following links or crossing a mount.
pub(super) fn follow(
    resolution: &Resolution<'_>,
    selector: &str,
    flags: i32,
) -> io::Result<Option<File>> {
    let mut walk = Walk {
        resolved: PathBuf::new(),
        pending: selector.split('/').map(str::to_owned).collect(),
        remaining_links: MAX_SYMLINKS,
    };
    while let Some(component) = walk.pending.pop_front() {
        if !walk.push(&component)? {
            continue;
        }
        let Some(entry) = pin(resolution, &walk.resolved)? else {
            return Ok(None);
        };
        if walk.pending.is_empty() && flags & libc::O_NOFOLLOW != 0 {
            return Ok(Some(entry));
        }
        if !walk.advance(resolution.roots.provider_path, &entry)? {
            return Ok(Some(entry));
        }
    }
    pin(resolution, &walk.resolved)
}

fn pin(resolution: &Resolution<'_>, path: &std::path::Path) -> io::Result<Option<File>> {
    let selector = if path.as_os_str().is_empty() {
        "."
    } else {
        path_text(path)?
    };
    let (host, provider) = resolution.open_entries(selector, OPEN_LEAF, NO_ALIASES)?;
    compare_entries(host, provider)
}

struct Walk {
    resolved: PathBuf,
    pending: VecDeque<String>,
    remaining_links: u8,
}

impl Walk {
    fn push(&mut self, component: &str) -> io::Result<bool> {
        match component {
            "" | "." => Ok(false),
            ".." if self.resolved.pop() => Ok(false),
            ".." => Err(refused()),
            name => {
                self.resolved.push(name);
                Ok(true)
            }
        }
    }

    fn advance(&mut self, workspace: &str, entry: &File) -> io::Result<bool> {
        let kind = entry.metadata()?.file_type();
        if kind.is_symlink() {
            self.expand(workspace, &link_target(entry)?)?;
            return Ok(true);
        }
        if !kind.is_dir() && !self.pending.is_empty() {
            return Err(refused());
        }
        Ok(!self.pending.is_empty())
    }

    fn expand(&mut self, workspace: &str, target: &str) -> io::Result<()> {
        self.remaining_links = self.remaining_links.checked_sub(1).ok_or_else(refused)?;
        self.resolved.pop();
        let relative = workspace_relative(workspace, target)?;
        if target.starts_with('/') {
            self.resolved.clear();
        }
        for part in relative.rsplit('/') {
            self.pending.push_front(part.to_owned());
        }
        Ok(())
    }
}

fn link_target(entry: &File) -> io::Result<String> {
    let mut bytes = [0_u8; 4096];
    // SAFETY: the empty name reads the pinned link. The buffer is live and writable.
    let count = unsafe {
        libc::readlinkat(
            entry.as_raw_fd(),
            c"".as_ptr(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
        )
    };
    let Ok(count) = usize::try_from(count) else {
        return Err(io::Error::last_os_error());
    };
    if count == 0 || count >= bytes.len() {
        return Err(refused());
    }
    std::str::from_utf8(&bytes[..count])
        .map(str::to_owned)
        .map_err(|_| refused())
}
