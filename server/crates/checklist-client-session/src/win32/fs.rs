//! Windows handle-based file identity, reparse-point checks, and contained opens.

mod extra;
mod ffi;
mod paths;

pub use extra::{
    file_fingerprint, open_regular_beneath, path_identity_and_links, read_ads,
    write_ads_preserving_mtime,
};
pub(crate) use ffi::close_if_valid;
pub(crate) use paths::extended_path;
pub use paths::{is_not_dir_error, split_relative, strip_verbatim};

use super::{INVALID_HANDLE, wide_null};
use ffi::{
    ByHandleFileInformation, CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TEMPORARY, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_ALL, FILE_TYPE_DISK,
    GENERIC_READ, GENERIC_WRITE, GetFileInformationByHandle, GetFileType,
    GetFinalPathNameByHandleW, IO_REPARSE_TAG_SYMLINK, OPEN_EXISTING, READ_CONTROL,
    filetime_to_unix, read_reparse_tag,
};
use paths::{ERROR_DIRECTORY, is_strictly_beneath, same_canonical_path};
use std::{
    ffi::{OsString, c_void},
    fs::File,
    io,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WinFileInfo {
    pub volume_serial: u64,
    pub file_index: u64,
    pub size: u64,
    pub links: u64,
    pub attributes: u32,
    pub reparse_tag: u32,
    pub mtime: (i64, i64),
    pub ctime: (i64, i64),
}

impl WinFileInfo {
    pub fn is_dir(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_DIRECTORY != 0 && !self.is_reparse_point()
    }

    pub fn is_reparse_point(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }

    pub fn is_symlink(&self) -> bool {
        self.is_reparse_point() && self.reparse_tag == IO_REPARSE_TAG_SYMLINK
    }

    pub fn is_regular_file(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_DIRECTORY == 0 && !self.is_reparse_point()
    }
}

pub(crate) fn create_file_w(
    path: &Path,
    access: u32,
    share: u32,
    security: *mut c_void,
    disposition: u32,
    flags: u32,
) -> io::Result<File> {
    let wide = wide_null(extended_path(path).as_os_str());
    // SAFETY: `wide` is NUL-terminated UTF-16; `security` is null or a valid `SECURITY_ATTRIBUTES`.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            share,
            security,
            disposition,
            flags,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `handle` is a fresh owned Win32 handle.
    Ok(File::from(unsafe { OwnedHandle::from_raw_handle(handle) }))
}

pub fn file_info(file: &File) -> io::Result<WinFileInfo> {
    let handle = file.as_raw_handle();
    // SAFETY: `handle` is an open Win32 file handle from `file`.
    if unsafe { GetFileType(handle) } != FILE_TYPE_DISK {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FILE_ACCESS_REQUIRED",
        ));
    }
    let mut raw = ByHandleFileInformation::default();
    // SAFETY: `handle` is valid and `raw` is a live `BY_HANDLE_FILE_INFORMATION`.
    if unsafe { GetFileInformationByHandle(handle, &raw mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let reparse_tag = if raw.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        read_reparse_tag(handle)?
    } else {
        0
    };
    Ok(WinFileInfo {
        volume_serial: u64::from(raw.volume_serial_number),
        file_index: (u64::from(raw.file_index_high) << 32) | u64::from(raw.file_index_low),
        size: (u64::from(raw.file_size_high) << 32) | u64::from(raw.file_size_low),
        links: u64::from(raw.number_of_links),
        attributes: raw.file_attributes,
        reparse_tag,
        mtime: filetime_to_unix(raw.last_write_time),
        ctime: filetime_to_unix(raw.creation_time),
    })
}

pub fn final_path(file: &File) -> io::Result<PathBuf> {
    let handle = file.as_raw_handle();
    let mut buf = vec![0u16; 512];
    loop {
        // SAFETY: `handle` is open and `buf` has `buf.len()` writable UTF-16 units.
        let len = unsafe {
            GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), buf.len() as u32, 0)
        } as usize;
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        if len < buf.len() {
            return Ok(PathBuf::from(OsString::from_wide(&buf[..len])));
        }
        buf.resize(len + 1, 0);
    }
}

pub fn open_nofollow(path: &Path, read_data: bool) -> io::Result<File> {
    let access = if read_data { GENERIC_READ } else { READ_CONTROL };
    let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
    create_file_w(
        path,
        access,
        FILE_SHARE_ALL,
        std::ptr::null_mut(),
        OPEN_EXISTING,
        flags,
    )
}

pub fn open_canonical_root(path: &Path) -> io::Result<File> {
    let refused = || io::Error::new(io::ErrorKind::InvalidData, "ROOT_MISMATCH");
    if !path.is_absolute() || path.parent().is_none() {
        return Err(refused());
    }
    let file = open_nofollow(path, false).map_err(|_| refused())?;
    let info = file_info(&file).map_err(|_| refused())?;
    if !info.is_dir() {
        return Err(refused());
    }
    let actual = final_path(&file).map_err(|_| refused())?;
    if !same_canonical_path(&actual, path) {
        return Err(refused());
    }
    Ok(file)
}

pub fn open_beneath_no_reparse(
    root: &File,
    relative: &str,
    read_data: bool,
    allow_leaf_symlink: bool,
) -> io::Result<(File, WinFileInfo)> {
    let root_info = file_info(root)?;
    if !root_info.is_dir() {
        return Err(outside_scope());
    }
    let root_path = final_path(root)?;
    let parts = split_relative(relative)?;
    let mut current = root_path.clone();
    for (idx, part) in parts.iter().enumerate() {
        current.push(part);
        let last = idx + 1 == parts.len();
        if let Some(found) = step_beneath(
            &current,
            last,
            read_data,
            root_info.volume_serial,
            &root_path,
            allow_leaf_symlink,
        )? {
            return Ok(found);
        }
    }
    Err(outside_scope())
}

fn step_beneath(
    current: &Path,
    last: bool,
    read_data: bool,
    root_volume: u64,
    root_path: &Path,
    allow_leaf_symlink: bool,
) -> io::Result<Option<(File, WinFileInfo)>> {
    let handle = open_nofollow(current, last && read_data)?;
    let info = file_info(&handle)?;
    if info.volume_serial != root_volume {
        return Err(outside_scope());
    }
    if last {
        check_leaf_node(&handle, &info, root_path, allow_leaf_symlink)?;
        return Ok(Some((handle, info)));
    }
    check_intermediate_dir(&info)?;
    Ok(None)
}

fn outside_scope() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "SOURCE_PATH_OUTSIDE_SCOPE")
}

fn check_leaf_node(
    handle: &File,
    info: &WinFileInfo,
    root_path: &Path,
    allow_leaf_symlink: bool,
) -> io::Result<()> {
    if info.is_reparse_point() {
        return (allow_leaf_symlink && info.is_symlink())
            .then_some(())
            .ok_or_else(outside_scope);
    }
    is_strictly_beneath(&final_path(handle)?, root_path)
        .then_some(())
        .ok_or_else(outside_scope)
}

fn check_intermediate_dir(info: &WinFileInfo) -> io::Result<()> {
    if info.is_reparse_point() {
        return Err(outside_scope());
    }
    if !info.is_dir() {
        return Err(io::Error::from_raw_os_error(ERROR_DIRECTORY));
    }
    Ok(())
}

pub fn create_delete_on_close_temp(prefix: &str) -> io::Result<File> {
    let path = std::env::temp_dir().join(format!("{prefix}-{}.tmp", uuid::Uuid::new_v4()));
    let mut sa = super::dacl::UserOnlySecurity::new(false)?;
    let flags = FILE_ATTRIBUTE_TEMPORARY | FILE_FLAG_DELETE_ON_CLOSE;
    let file = create_file_w(
        &path,
        GENERIC_READ | GENERIC_WRITE,
        0,
        sa.as_mut_ptr(),
        CREATE_NEW,
        flags,
    )?;
    if super::dacl::verify_user_only_dacl(&file).is_err() {
        drop(file);
        return Err(io::Error::other("FILE_ACCESS_REQUIRED"));
    }
    Ok(file)
}

pub fn read_link_target(root: &File, relative: &str) -> io::Result<String> {
    let mut path = final_path(root)?;
    for part in split_relative(relative)? {
        path.push(part);
    }
    let target = std::fs::read_link(&path)?;
    let text = target.to_str().ok_or_else(outside_scope)?;
    Ok(text.replace('\\', "/"))
}

pub fn open_for_read_checked(path: &Path) -> io::Result<(File, WinFileInfo)> {
    let file = open_nofollow(path, true)?;
    let info = file_info(&file)?;
    Ok((file, info))
}
