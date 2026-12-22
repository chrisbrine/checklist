use checklist_client::commands::mcp::channel::FLEET_WORKSPACE_STORAGE_PREFIX;
use checklist_domain::authority::filesystem_storage_id;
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

pub(super) fn filesystem(directory: &File) -> io::Result<libc::statfs> {
    let mut info = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: fstatfs initializes a statfs through its output pointer on success.
    if unsafe { libc::fstatfs(directory.as_raw_fd(), info.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call above succeeded, so the kernel initialized the structure.
    Ok(unsafe { info.assume_init() })
}

pub(super) fn storage(directory: &File) -> io::Result<String> {
    let info = filesystem(directory)?;
    let kind = i128::from(info.f_type);
    if kind == i128::from(libc::XFS_SUPER_MAGIC) {
        // XFS statfs reports the device number, which can change across boots.
        return xfs_storage(directory);
    }
    if kind == i128::from(libc::BTRFS_SUPER_MAGIC) {
        return btrfs_storage(directory);
    }
    case_flags_supported(kind)?;
    if size_of_val(&info.f_fsid) != 8 {
        return Err(unidentified());
    }
    // SAFETY: on Linux fsid_t stores two C integers; the size is checked above.
    let [first, second] = unsafe { (&raw const info.f_fsid).cast::<[u32; 2]>().read_unaligned() };
    if first == 0 && second == 0 {
        return storage_uuid(directory);
    }
    storage_id(kind, first, second)
}

fn unidentified() -> io::Error {
    io::Error::other("FILE_SCOPE_STORAGE_UNAVAILABLE")
}

fn btrfs_storage(directory: &File) -> io::Result<String> {
    // f_fsid mixes in the subvolume number. A parent and a bind of its
    // nested subvolume must contend in one filesystem-wide namespace.
    let file = File::open(super::descriptor_path(directory))?;
    let request = libc::_IOR::<[u8; 1024]>(0x94, 31);
    let mut info = [0u8; 1024];
    // SAFETY: linux/btrfs.h BTRFS_IOC_FS_INFO uses a 1 KiB in/out buffer.
    if unsafe { libc::ioctl(file.as_raw_fd(), request, info.as_mut_ptr()) } != 0 {
        return Err(unidentified());
    }
    btrfs_id(&info)
}

fn btrfs_id(info: &[u8; 1024]) -> io::Result<String> {
    // struct btrfs_ioctl_fs_info_args begins with two u64s, then fsid.
    uuid_id(&info[16..32], 16)
}

// Some drivers do not populate f_fsid. Ask the kernel for the filesystem
// UUID before refusing. Never fall back to a path or per-mount number.
fn storage_uuid(directory: &File) -> io::Result<String> {
    let file = File::open(super::descriptor_path(directory))?;
    // linux/fs.h FS_IOC_GETFSUUID returns fsuuid2 (u8 length, u8 uuid[16]).
    let request = libc::_IOR::<[u8; 17]>(0x15, 0);
    let mut data = [0u8; 17];
    // SAFETY: data holds the complete kernel output and file stays open.
    if unsafe { libc::ioctl(file.as_raw_fd(), request, data.as_mut_ptr()) } != 0 {
        return Err(unidentified());
    }
    uuid_id(&data[1..], data[0])
}

fn uuid_id(bytes: &[u8], length: u8) -> io::Result<String> {
    let uuid = bytes.get(..usize::from(length)).ok_or_else(unidentified)?;
    if uuid.iter().all(|byte| *byte == 0) {
        return Err(unidentified());
    }
    Ok(filesystem_storage_id(uuid))
}

fn storage_id(kind: i128, first: u32, second: u32) -> io::Result<String> {
    if kind == 0 || (first == 0 && second == 0) {
        return Err(unidentified());
    }
    // Keep current reservations and frozen batches in the same namespace.
    if kind == i128::from(libc::EXT4_SUPER_MAGIC) {
        return Ok(format!(
            "{FLEET_WORKSPACE_STORAGE_PREFIX}{first:08x}{second:08x}"
        ));
    }
    Ok(filesystem_storage_id(
        format!("statfs:{kind:x}:{first:08x}{second:08x}").as_bytes(),
    ))
}

// Linux xfs_fs.h, xfs_fsop_geom_v1. Use the original ABI even on newer kernels.
#[repr(C)]
#[derive(Default)]
struct Geometry {
    sizes: [u32; 8],
    blocks: [u64; 4],
    uuid: [u8; 16],
    stripe_and_version: [u32; 3],
    flags: u32,
    sector_sizes: [u32; 3],
}

fn xfs_storage(directory: &File) -> io::Result<String> {
    const ASCII_CI: u32 = 1 << 12;
    let file = File::open(super::descriptor_path(directory))?;
    let request = libc::_IOR::<Geometry>(u32::from(b'X'), 100);
    let mut geometry = Geometry::default();
    // SAFETY: the pinned directory stays open and the ioctl writes one v1 geometry.
    if unsafe { libc::ioctl(file.as_raw_fd(), request, &raw mut geometry) } != 0 {
        return Err(unidentified());
    }
    if geometry.flags & ASCII_CI != 0 {
        return Err(case_unknown());
    }
    uuid_id(&geometry.uuid, 16)
}

fn case_unknown() -> io::Error {
    io::Error::other("FILE_SCOPE_CASE_UNVERIFIED")
}

fn case_flags_supported(kind: i128) -> io::Result<()> {
    // GETFLAGS on e.g. NTFS3 nocase may report zero despite folding
    // names. Require a driver with defined per-directory case semantics.
    if [
        libc::EXT4_SUPER_MAGIC,
        libc::F2FS_SUPER_MAGIC,
        libc::TMPFS_MAGIC,
    ]
    .into_iter()
    .any(|magic| i128::from(magic) == kind)
    {
        return Ok(());
    }
    Err(case_unknown())
}

pub(super) fn require_case_sensitive(directory: &File) -> io::Result<()> {
    const FS_CASEFOLD: libc::c_long = 0x4000_0000;
    let kind = i128::from(filesystem(directory)?.f_type);
    // No mount crossings are admitted. XFS volume flags were checked at
    // the root and Btrfs names are case sensitive across subvolumes.
    if kind == i128::from(libc::XFS_SUPER_MAGIC) || kind == i128::from(libc::BTRFS_SUPER_MAGIC) {
        return Ok(());
    }
    case_flags_supported(kind)?;
    let directory = File::open(super::descriptor_path(directory))?;
    let mut flags: libc::c_long = 0;
    // SAFETY: FS_IOC_GETFLAGS writes the filesystem flags to the supplied integer.
    let result =
        unsafe { libc::ioctl(directory.as_raw_fd(), libc::FS_IOC_GETFLAGS, &raw mut flags) };
    if result != 0 || flags & FS_CASEFOLD != 0 {
        return Err(case_unknown());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_preserves_existing_ids_and_separates_other_filesystems() {
        assert_eq!(
            storage_id(libc::EXT4_SUPER_MAGIC.into(), 1, 2).unwrap(),
            "fleet-ext4-0000000100000002"
        );
        assert!(storage_id(1, 0, 0).is_err());
        assert!(storage_id(0, 1, 2).is_err());
        let id = storage_id(1, 2, 3).unwrap();
        assert!(checklist_domain::authority::fleet_workspace_storage(&id));
        assert_ne!(storage_id(2, 2, 3).unwrap(), id);
        assert_ne!(storage_id(1, 2, 4).unwrap(), id);
    }

    #[test]
    fn filesystem_uuid_must_be_present_and_fit_the_kernel_buffer() {
        assert!(uuid_id(&[1; 16], 0).is_err());
        assert!(uuid_id(&[0; 16], 16).is_err());
        assert!(uuid_id(&[1; 16], 17).is_err());
        assert_eq!(
            uuid_id(&[1; 16], 8).unwrap(),
            filesystem_storage_id(&[1; 8])
        );
    }

    #[test]
    fn clear_generic_flags_do_not_prove_case_sensitivity() {
        for kind in [0x5346544e, 0x7366746e, 0x12345678] {
            assert_eq!(
                case_flags_supported(kind).unwrap_err().to_string(),
                "FILE_SCOPE_CASE_UNVERIFIED"
            );
        }
        for kind in [
            libc::EXT4_SUPER_MAGIC,
            libc::TMPFS_MAGIC,
            libc::F2FS_SUPER_MAGIC,
        ] {
            assert!(case_flags_supported(kind.into()).is_ok());
        }
    }

    #[test]
    fn btrfs_binds_share_storage_and_overlapping_subtrees() {
        let mut info = [0; 1024];
        assert!(btrfs_id(&info).is_err());
        info[16..32].fill(1);
        let parent = btrfs_id(&info).unwrap();
        info[0..16].fill(2);
        info[32..].fill(3);
        assert_eq!(parent, btrfs_id(&info).unwrap());
        let mounts = layout(&[
            "10 1 0:1 / /w rw - btrfs /dev/test rw",
            "20 1 0:2 /sub /bind rw - btrfs /dev/test rw",
        ]);
        let direct = mounts.physical(Path::new("/w/sub/file"), 10).unwrap();
        let alias = mounts.physical(Path::new("/bind/file"), 20).unwrap();
        assert_eq!(direct, alias);
        let subtree = mounts.physical(Path::new("/w/sub"), 10).unwrap();
        assert!(alias.starts_with(subtree));
    }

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
