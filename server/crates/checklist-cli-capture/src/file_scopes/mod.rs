//! Match paths in the admitted provider and host namespaces before attesting.
mod aliases;
pub mod contained;
mod mount_layout;
mod open;
mod storage_alias;
use checklist_client::commands::mcp::channel::{FileScope, RequestedFile};
use mount_layout::MountLayout;
pub use open::{descriptor_path, open_at};
use std::time::Instant;
use std::{
    fs::{File, read_link},
    io,
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    path::{Path, PathBuf},
};

const RESOLVE: u64 = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_MAGICLINKS | libc::RESOLVE_NO_XDEV;

pub struct Roots<'a> {
    pub host: &'a File,
    pub provider: &'a OwnedFd,
    pub host_path: &'a str,
    pub provider_path: &'a str,
    pub provider_mountinfo: &'a Path,
}

pub struct ResolvedScopes {
    pub root: String,
    pub storage: String,
    pub files: Vec<FileScope>,
}

struct Resolution<'a> {
    roots: Roots<'a>,
    host_mounts: MountLayout,
    provider_mounts: MountLayout,
    physical_root: PathBuf,
    storage: String,
    deadline: Instant,
}

pub fn resolve(
    roots: Roots<'_>,
    files: &[RequestedFile],
    frozen: bool,
    deadline: Instant,
) -> io::Result<ResolvedScopes> {
    let host_table = Path::new("/proc/self/mountinfo");
    let host_mounts = MountLayout::read(host_table)?;
    let provider_mounts = MountLayout::read(roots.provider_mountinfo)?;
    let physical_root =
        host_mounts.physical(Path::new(roots.host_path), mount_layout::id(roots.host)?)?;
    check_provider_root(&roots, &provider_mounts, &physical_root)?;
    let storage = mount_layout::storage(roots.host)?;
    let resolution = Resolution {
        roots,
        host_mounts,
        provider_mounts,
        physical_root,
        storage,
        deadline,
    };
    let files = resolution.confirm(files, frozen, host_table)?;
    let mut scopes = ResolvedScopes {
        root: path_text(&resolution.physical_root)?.into(),
        storage: resolution.storage,
        files,
    };
    storage_alias::apply(&mut scopes)?;
    Ok(scopes)
}

fn check_provider_root(
    roots: &Roots<'_>,
    mounts: &MountLayout,
    physical_root: &Path,
) -> io::Result<()> {
    let actual = mounts.physical(
        Path::new(roots.provider_path),
        mount_layout::id(roots.provider)?,
    )?;
    if actual != physical_root {
        return Err(refused());
    }
    Ok(())
}

impl Resolution<'_> {
    fn confirm(
        &self,
        files: &[RequestedFile],
        frozen: bool,
        host_table: &Path,
    ) -> io::Result<Vec<FileScope>> {
        let first = self.resolve_list(files, frozen)?;
        if first != self.resolve_list(files, frozen)?
            || self.host_mounts != MountLayout::read(host_table)?
            || self.provider_mounts != MountLayout::read(self.roots.provider_mountinfo)?
        {
            return Err(refused());
        }
        Ok(first)
    }

    fn resolve_list(&self, files: &[RequestedFile], frozen: bool) -> io::Result<Vec<FileScope>> {
        let workspace = if frozen {
            path_text(&self.physical_root)?
        } else {
            self.roots.provider_path
        };
        files
            .iter()
            .map(|file| self.coordinates(relative(workspace, &file.path)?, file))
            .collect()
    }

    fn coordinates(&self, selector: &str, file: &RequestedFile) -> io::Result<FileScope> {
        let selector = Path::new(selector);
        let canonical = canonical_path(self, selector)?;
        let declared = match (selector.parent(), selector.file_name()) {
            (Some(parent), Some(leaf)) => canonical_path(self, parent)?.join(leaf),
            _ => PathBuf::from(self.roots.host_path),
        };
        self.no_shadow(&canonical)?;
        self.no_shadow(&declared)?;
        Ok(FileScope {
            storage_id: self.storage.clone(),
            canonical_path: self.physical_coordinate(&canonical)?,
            declared_path: self.physical_coordinate(&declared)?,
            access: file.access,
        })
    }

    fn physical_coordinate(&self, path: &Path) -> io::Result<String> {
        let suffix = path
            .strip_prefix(self.roots.host_path)
            .map_err(|_| refused())?;
        if suffix.as_os_str().is_empty() {
            return Ok(path_text(&self.physical_root)?.to_owned());
        }
        Ok(path_text(&self.physical_root.join(suffix))?.to_owned())
    }

    fn no_shadow(&self, path: &Path) -> io::Result<()> {
        let host_root = Path::new(self.roots.host_path);
        let provider_root = Path::new(self.roots.provider_path);
        let relative = path.strip_prefix(host_root).map_err(|_| refused())?;
        self.host_mounts.no_shadow(host_root, path)?;
        self.provider_mounts
            .no_shadow(provider_root, &provider_root.join(relative))
    }

    fn open_pair(&self, selector: &str, flags: i32) -> io::Result<Option<File>> {
        let (host, provider) = self.open_entries(selector, flags, RESOLVE)?;
        if [host.as_ref().err(), provider.as_ref().err()]
            .into_iter()
            .flatten()
            .any(|error| error.raw_os_error() == Some(libc::EXDEV))
        {
            return aliases::follow(self, selector, flags);
        }
        compare_entries(host, provider)
    }

    fn open_entries(
        &self,
        selector: &str,
        flags: i32,
        resolve: u64,
    ) -> io::Result<(io::Result<OwnedFd>, io::Result<OwnedFd>)> {
        if Instant::now() >= self.deadline {
            return Err(io::Error::other("FILE_SCOPE_TIMEOUT"));
        }
        let host = open_at(self.roots.host.as_fd(), selector, flags, resolve);
        let provider = open_at(self.roots.provider.as_fd(), selector, flags, resolve);
        Ok((host, provider))
    }

    fn open_ancestor(&self, ancestor: &Path) -> io::Result<Option<File>> {
        let selector = path_text(ancestor)?;
        let target = self.open_pair(selector, libc::O_PATH)?;
        if target.is_none()
            && self
                .open_pair(selector, libc::O_PATH | libc::O_NOFOLLOW)?
                .is_some()
        {
            return Err(refused());
        }
        Ok(target)
    }
}

fn canonical_path(resolution: &Resolution<'_>, path: &Path) -> io::Result<PathBuf> {
    let root = Path::new(resolution.roots.host_path);
    for ancestor in path
        .ancestors()
        .take_while(|path| !path.as_os_str().is_empty())
    {
        if let Some(target) = resolution.open_ancestor(ancestor)? {
            return resolved_target(root, path, ancestor, target);
        }
    }
    if !path.as_os_str().is_empty() {
        mount_layout::require_case_sensitive(resolution.roots.host)?;
    }
    Ok(root.join(path))
}

fn compare_entries(
    host: io::Result<OwnedFd>,
    provider: io::Result<OwnedFd>,
) -> io::Result<Option<File>> {
    match (host, provider) {
        (Ok(host), Ok(provider)) => Ok(Some(match_entries(host, provider)?)),
        (Err(host), Err(provider))
            if host.kind() == io::ErrorKind::NotFound
                && provider.kind() == io::ErrorKind::NotFound =>
        {
            Ok(None)
        }
        _ => Err(refused()),
    }
}

fn match_entries(host: OwnedFd, provider: OwnedFd) -> io::Result<File> {
    let host = File::from(host);
    let (physical, admitted) = (host.metadata()?, File::from(provider).metadata()?);
    if (physical.dev(), physical.ino()) != (admitted.dev(), admitted.ino()) {
        return Err(refused());
    }
    Ok(host)
}

fn relative<'a>(workspace: &str, path: &'a str) -> io::Result<&'a str> {
    let relative = workspace_relative(workspace, path)?;
    if path == workspace
        || relative
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".."))
    {
        Ok(relative)
    } else {
        Err(io::Error::other("FILE_SCOPE_INVALID_PATH"))
    }
}

fn workspace_relative<'a>(workspace: &str, path: &'a str) -> io::Result<&'a str> {
    if path == workspace {
        return Ok(".");
    }
    if !path.starts_with('/') {
        return Ok(path);
    }
    let outside = || io::Error::other("FILE_SCOPE_OUTSIDE_WORKSPACE");
    let suffix = path.strip_prefix(workspace).ok_or_else(outside)?;
    if workspace == "/" {
        return Ok(suffix);
    }
    suffix.strip_prefix('/').ok_or_else(outside)
}

fn resolved_target(
    root: &Path,
    request: &Path,
    ancestor: &Path,
    target: File,
) -> io::Result<PathBuf> {
    let metadata = target.metadata()?;
    let suffix = request.strip_prefix(ancestor).map_err(|_| refused())?;
    if metadata.nlink() == 0
        || !(metadata.is_dir()
            || metadata.is_file() && metadata.nlink() == 1 && suffix.as_os_str().is_empty())
    {
        return Err(refused());
    }
    let path = read_link(descriptor_path(&target))?;
    if !path.starts_with(root) {
        return Err(refused());
    }
    if suffix.as_os_str().is_empty() {
        Ok(path)
    } else {
        mount_layout::require_case_sensitive(&target)?;
        Ok(path.join(suffix))
    }
}

fn path_text(path: &Path) -> io::Result<&str> {
    path.to_str().ok_or_else(refused)
}

pub(super) fn refused() -> io::Error {
    io::Error::other("FILE_ACCESS_REQUIRED")
}

#[cfg(test)]
mod tests;
