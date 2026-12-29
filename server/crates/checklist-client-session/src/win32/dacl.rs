//! Windows user-only protected DACL creation and verification (mode 0600/0700 equivalent).

mod ffi;

use super::{
    fs::{create_file_w, extended_path, file_info, open_nofollow},
    wide_null,
};
use ffi::{
    CREATE_NEW, CreateDirectoryW, DACL_SECURITY_INFORMATION, ERROR_ALREADY_EXISTS, EqualSid,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_ALL, GENERIC_READ,
    GENERIC_WRITE, GetSecurityDescriptorDacl, GetSecurityInfo, LocalSd, OPEN_EXISTING,
    OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, READ_CONTROL, SE_FILE_OBJECT,
    SecurityAttributes, SetSecurityInfo, WRITE_DAC, build_user_only_sd, current_user_token_buf,
    token_user_sid, verify_dacl_aces,
};
use std::{
    ffi::c_void,
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(crate) struct UserOnlySecurity {
    _sd: LocalSd,
    attrs: SecurityAttributes,
}

impl UserOnlySecurity {
    pub(crate) fn new(is_dir: bool) -> io::Result<Self> {
        let sd = build_user_only_sd(is_dir)?;
        let attrs = SecurityAttributes {
            length: size_of::<SecurityAttributes>() as u32,
            security_descriptor: sd.0,
            inherit_handle: 0,
        };
        Ok(Self { _sd: sd, attrs })
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut c_void {
        (&raw mut self.attrs).cast()
    }
}

fn apply_user_only_dacl(file: &File, is_dir: bool) -> io::Result<()> {
    let sd = build_user_only_sd(is_dir)?;
    let (mut present, mut defaulted) = (0i32, 0i32);
    let mut dacl: *mut c_void = std::ptr::null_mut();
    // SAFETY: `sd.0` is a valid security descriptor from `build_user_only_sd`.
    if unsafe {
        GetSecurityDescriptorDacl(sd.0, &raw mut present, &raw mut dacl, &raw mut defaulted)
    } == 0
        || present == 0
        || dacl.is_null()
    {
        return Err(io::Error::last_os_error());
    }
    let flags = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
    // SAFETY: `file` is open with WRITE_DAC and `dacl` lives inside `sd`.
    let status = unsafe {
        SetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            flags,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
}

pub fn verify_user_only_dacl(file: &File) -> io::Result<()> {
    let not_private = || io::Error::new(ErrorKind::InvalidData, "not private");
    let token_buf = current_user_token_buf()?;
    let user_sid = token_user_sid(&token_buf)?;
    let (mut owner, mut dacl, mut raw_sd) = (
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    );
    // SAFETY: `file` is open and `GetSecurityInfo` allocates `raw_sd`.
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &raw mut owner,
            std::ptr::null_mut(),
            &raw mut dacl,
            std::ptr::null_mut(),
            &raw mut raw_sd,
        )
    };
    if status != 0 || raw_sd.is_null() {
        return Err(not_private());
    }
    let _sd = LocalSd(raw_sd);
    if owner.is_null() || dacl.is_null() {
        return Err(not_private());
    }
    // SAFETY: both `owner` and `user_sid` are valid SIDs in live buffers.
    if unsafe { EqualSid(owner, user_sid) } == 0 {
        return Err(not_private());
    }
    verify_dacl_aces(raw_sd, dacl, user_sid).ok_or_else(not_private)
}

pub fn create_private_dir(path: &Path) -> io::Result<File> {
    private_dir(path, FILE_SHARE_ALL)
}

/// Hold an app-owned directory against replacement while accessing its children.
pub fn pin_private_dir(path: &Path) -> io::Result<File> {
    const FILE_SHARE_READ: u32 = 0x1;
    private_dir(path, FILE_SHARE_READ)
}

fn private_dir(path: &Path, share: u32) -> io::Result<File> {
    let wide = wide_null(extended_path(path).as_os_str());
    let mut sa = UserOnlySecurity::new(true)?;
    // SAFETY: `wide` is NUL-terminated and `sa` holds a valid SECURITY_ATTRIBUTES.
    if unsafe { CreateDirectoryW(wide.as_ptr(), sa.as_mut_ptr()) } == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_ALREADY_EXISTS) {
            return Err(err);
        }
    }
    let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
    let dir = create_file_w(
        path,
        READ_CONTROL | WRITE_DAC,
        share,
        std::ptr::null_mut(),
        OPEN_EXISTING,
        flags,
    )?;
    if !file_info(&dir)?.is_dir() {
        return Err(io::Error::other("FILE_ACCESS_REQUIRED"));
    }
    apply_user_only_dacl(&dir, true)?;
    verify_user_only_dacl(&dir)?;
    Ok(dir)
}

/// Create a nested chain of user-only private directories under `base`, returning the leaf path.
pub fn create_private_dir_tree(base: &Path, segments: &[&str]) -> io::Result<PathBuf> {
    let mut current = base.to_path_buf();
    for seg in segments {
        current.push(seg);
        create_private_dir(&current)?;
    }
    Ok(current)
}

pub fn write_private_file(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let temp = dir.join(format!(".{name}.{}", Uuid::new_v4()));
    let mut sa = UserOnlySecurity::new(false)?;
    let mut file = create_file_w(
        &temp,
        GENERIC_READ | GENERIC_WRITE | READ_CONTROL | WRITE_DAC,
        0,
        sa.as_mut_ptr(),
        CREATE_NEW,
        FILE_FLAG_OPEN_REPARSE_POINT,
    )?;
    let result = (|| {
        apply_user_only_dacl(&file, false)?;
        verify_user_only_dacl(&file)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        let dest = dir.join(name);
        reject_reparse_if_present(&dest)?;
        fs::rename(&temp, &dest)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn reject_reparse_if_present(path: &Path) -> io::Result<()> {
    match open_nofollow(path, false) {
        Ok(existing) => {
            if file_info(&existing)?.is_reparse_point() {
                return Err(io::Error::new(ErrorKind::InvalidData, "target is a link"));
            }
            Ok(())
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

pub fn read_private_file(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let not_private = || io::Error::new(ErrorKind::InvalidData, "file is not private");
    let file = open_nofollow(path, true)?;
    let info = file_info(&file)?;
    if !info.is_regular_file() || info.links != 1 {
        return Err(not_private());
    }
    verify_user_only_dacl(&file).map_err(|_| not_private())?;
    read_capped(file, info.size, max_bytes)
}

fn read_capped(file: File, observed_size: u64, limit: u64) -> io::Result<Vec<u8>> {
    if observed_size > limit {
        return Err(io::Error::new(ErrorKind::InvalidData, "file too large"));
    }
    let mut out = Vec::with_capacity(observed_size.min(64 * 1024) as usize);
    let mut limited = file.take(limit.saturating_add(1));
    limited.read_to_end(&mut out)?;
    if out.len() as u64 > limit {
        return Err(io::Error::new(ErrorKind::InvalidData, "file too large"));
    }
    Ok(out)
}
