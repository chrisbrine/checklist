use checklist_client::commands::mcp::channel::FLEET_WORKSPACE_STORAGE_PREFIX;
use std::{
    fs::File,
    io::{self, Read},
    mem::{MaybeUninit, size_of_val},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
};

const MOUNT_TABLE_BYTES: u64 = 1024 * 1024;

#[derive(Eq, PartialEq)]
pub(super) struct MountLayout(Vec<Mount>);

#[derive(Eq, PartialEq)]
struct Mount {
    id: u64,
    root: PathBuf,
    point: PathBuf,
}

impl MountLayout {
    pub(super) fn read(path: &Path) -> io::Result<Self> {
        let mut text = String::new();
        File::open(path)?
            .take(MOUNT_TABLE_BYTES + 1)
            .read_to_string(&mut text)?;
        if text.len() as u64 > MOUNT_TABLE_BYTES {
            return Err(super::refused());
        }
        Ok(Self(
            text.lines().map(Mount::parse).collect::<io::Result<_>>()?,
        ))
    }

    pub(super) fn physical(&self, path: &Path, mount_id: u64) -> io::Result<PathBuf> {
        let mount = self
            .0
            .iter()
            .find(|item| item.id == mount_id)
            .ok_or_else(super::refused)?;
        let suffix = path
            .strip_prefix(&mount.point)
            .map_err(|_| super::refused())?;
        if suffix.as_os_str().is_empty() {
            Ok(mount.root.clone())
        } else {
            Ok(mount.root.join(suffix))
        }
    }

    pub(super) fn no_shadow(&self, workspace: &Path, path: &Path) -> io::Result<()> {
        if self.0.iter().any(|mount| {
            mount.point != workspace
                && mount.point.starts_with(workspace)
                && (path.starts_with(&mount.point) || mount.point.starts_with(path))
        }) {
            return Err(super::refused());
        }
        Ok(())
    }
}

impl Mount {
    fn parse(line: &str) -> io::Result<Self> {
        let mut fields = line.split_ascii_whitespace();
        let id = fields
            .next()
            .and_then(|value| value.parse().ok())
            .ok_or_else(super::refused)?;
        let mut fields = fields.skip(2);
        let root = fields.next().ok_or_else(super::refused)?;
        let point = fields.next().ok_or_else(super::refused)?;
        Ok(Self {
            id,
            root: mount_path(root),
            point: mount_path(point),
        })
    }
}

pub(super) fn id(descriptor: &impl AsRawFd) -> io::Result<u64> {
    let mut data = MaybeUninit::<libc::statx>::uninit();
    // SAFETY: the empty name selects the open descriptor; statx fills its output on success.
    let result = unsafe {
        libc::statx(
            descriptor.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH,
            libc::STATX_MNT_ID,
            data.as_mut_ptr(),
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel initialized the structure on successful return.
    let data = unsafe { data.assume_init() };
    if data.stx_mask & libc::STATX_MNT_ID == 0 || data.stx_mnt_id == 0 {
        return Err(super::refused());
    }
    Ok(data.stx_mnt_id)
}

fn mount_path(value: &str) -> PathBuf {
    value
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
        .into()
}

pub(super) fn storage(directory: &File) -> io::Result<String> {
    let mut info = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: fstatfs initializes a statfs through its output pointer on success.
    if unsafe { libc::fstatfs(directory.as_raw_fd(), info.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call above succeeded, so the kernel initialized the structure.
    let info = unsafe { info.assume_init() };
    if i128::from(info.f_type) != i128::from(libc::EXT4_SUPER_MAGIC)
        || size_of_val(&info.f_fsid) != 8
    {
        return Err(super::refused());
    }
    // SAFETY: on Linux fsid_t stores two C integers; the size is checked above.
    let [first, second] = unsafe { (&raw const info.f_fsid).cast::<[u32; 2]>().read_unaligned() };
    if first == 0 && second == 0 {
        return Err(super::refused());
    }
    Ok(format!(
        "{FLEET_WORKSPACE_STORAGE_PREFIX}{first:08x}{second:08x}"
    ))
}

pub(super) fn require_case_sensitive(directory: &File) -> io::Result<()> {
    const EXT4_CASEFOLD: libc::c_long = 0x4000_0000;
    let directory = File::open(super::descriptor_path(directory))?;
    let mut flags: libc::c_long = 0;
    // SAFETY: FS_IOC_GETFLAGS writes the filesystem flags to the supplied integer.
    let result =
        unsafe { libc::ioctl(directory.as_raw_fd(), libc::FS_IOC_GETFLAGS, &raw mut flags) };
    if result != 0 || flags & EXT4_CASEFOLD != 0 {
        return Err(super::refused());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(rows: &[&str]) -> MountLayout {
        MountLayout(
            rows.iter()
                .map(|line| Mount::parse(line).unwrap())
                .collect(),
        )
    }

    #[test]
    fn file_scope_mount_aliases_share_the_same_physical_coordinates() {
        let mounts = layout(&[
            "10 1 8:2 / / rw - ext4 /dev/test rw",
            "11 10 8:2 /srv/Work\\040Trees /workspaces rw - ext4 /dev/test rw",
            "12 10 8:2 /srv/Work\\040Trees/checklist /peer rw - ext4 /dev/test rw",
        ]);
        let first = mounts
            .physical(Path::new("/workspaces/checklist/src/app.rs"), 11)
            .unwrap();
        let second = mounts.physical(Path::new("/peer/src/app.rs"), 12).unwrap();
        assert_eq!(first, Path::new("/srv/Work Trees/checklist/src/app.rs"));
        assert_eq!(first, second);
        assert!(mounts.physical(Path::new("/peer/src/app.rs"), 11).is_err());
    }

    #[test]
    fn file_scope_mount_mapping_ignores_a_hidden_mount() {
        let mounts = layout(&[
            "10 1 8:2 / / rw - ext4 /dev/test rw",
            "11 10 8:3 /shadow /workspaces rw - ext4 /dev/test2 rw",
            "12 11 8:2 /srv/workspaces /workspaces rw - ext4 /dev/test rw",
        ]);
        let dir = Path::new("/workspaces/checklist");
        assert_eq!(
            mounts.physical(dir, 12).unwrap(),
            Path::new("/srv/workspaces/checklist")
        );
        assert!(mounts.physical(dir, 99).is_err());
    }

    #[test]
    fn file_scope_mount_shadow_rejects_the_directory_and_its_files() {
        let mounts = layout(&[
            "10 1 8:2 /srv/workspaces /workspaces rw - ext4 /dev/test rw",
            "11 10 8:2 /foreign /workspaces/checklist/src/vendor rw - ext4 /dev/test rw",
        ]);
        let root = Path::new("/workspaces/checklist");
        for path in ["src", "src/vendor", "src/vendor/new.rs"] {
            assert!(mounts.no_shadow(root, &root.join(path)).is_err());
        }
        assert!(mounts.no_shadow(root, &root.join("src/vendor2")).is_ok());
    }
}
