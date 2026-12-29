//! Win32 advapi32/kernel32 security descriptor FFI and ACE inspection.

use super::super::{Handle, LocalFree, fs::close_if_valid, wide_str};
use std::{ffi::c_void, io};

const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_USER_CLASS: u32 = 1;
const SDDL_REVISION_1: u32 = 1;
pub(super) const SE_FILE_OBJECT: u32 = 1;
pub(super) const OWNER_SECURITY_INFORMATION: u32 = 0x0000_0001;
pub(super) const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
pub(super) const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;
const SE_DACL_PRESENT: u16 = 0x0004;
const SE_DACL_PROTECTED: u16 = 0x1000;
const ACL_SIZE_INFORMATION_CLASS: u32 = 2;
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const INHERITED_ACE: u8 = 0x10;
pub(super) const GENERIC_READ: u32 = 0x8000_0000;
pub(super) const GENERIC_WRITE: u32 = 0x4000_0000;
pub(super) const READ_CONTROL: u32 = 0x0002_0000;
pub(super) const WRITE_DAC: u32 = 0x0004_0000;
pub(super) const FILE_SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
pub(super) const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
pub(super) const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
pub(super) const CREATE_NEW: u32 = 1;
pub(super) const OPEN_EXISTING: u32 = 3;
pub(super) const ERROR_ALREADY_EXISTS: i32 = 183;

#[repr(C)]
pub(super) struct SecurityAttributes {
    pub(super) length: u32,
    pub(super) security_descriptor: *mut c_void,
    pub(super) inherit_handle: i32,
}

#[repr(C)]
struct AclSizeInformation {
    ace_count: u32,
    acl_bytes_in_use: u32,
    acl_bytes_free: u32,
}

#[repr(C)]
struct AceHeader {
    ace_type: u8,
    ace_flags: u8,
    ace_size: u16,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> Handle;
    pub(super) fn CreateDirectoryW(path: *const u16, security: *mut c_void) -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
    fn GetTokenInformation(
        token: Handle,
        class: u32,
        info: *mut c_void,
        len: u32,
        ret_len: *mut u32,
    ) -> i32;
    fn ConvertSidToStringSidW(sid: *mut c_void, out: *mut *mut u16) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        sddl: *const u16,
        revision: u32,
        sd: *mut *mut c_void,
        sd_size: *mut u32,
    ) -> i32;
    pub(super) fn GetSecurityDescriptorDacl(
        sd: *mut c_void,
        present: *mut i32,
        dacl: *mut *mut c_void,
        defaulted: *mut i32,
    ) -> i32;
    fn GetSecurityDescriptorControl(
        sd: *mut c_void,
        control: *mut u16,
        revision: *mut u32,
    ) -> i32;
    pub(super) fn SetSecurityInfo(
        handle: Handle,
        kind: u32,
        info: u32,
        owner: *mut c_void,
        group: *mut c_void,
        dacl: *mut c_void,
        sacl: *mut c_void,
    ) -> u32;
    pub(super) fn GetSecurityInfo(
        handle: Handle,
        kind: u32,
        info: u32,
        owner: *mut *mut c_void,
        group: *mut *mut c_void,
        dacl: *mut *mut c_void,
        sacl: *mut *mut c_void,
        sd: *mut *mut c_void,
    ) -> u32;
    fn GetAclInformation(dacl: *mut c_void, info: *mut c_void, len: u32, class: u32) -> i32;
    fn GetAce(dacl: *mut c_void, index: u32, ace: *mut *mut c_void) -> i32;
    pub(super) fn EqualSid(a: *mut c_void, b: *mut c_void) -> i32;
}

pub(super) struct LocalSd(pub(super) *mut c_void);

impl Drop for LocalSd {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: pointer was allocated by Win32 security APIs with LocalAlloc.
            unsafe {
                LocalFree(self.0);
            }
        }
    }
}

pub(super) fn current_user_token_buf() -> io::Result<Vec<u8>> {
    let mut token: Handle = std::ptr::null_mut();
    // SAFETY: GetCurrentProcess returns pseudo-handle; OpenProcessToken writes `token`.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut needed = 0u32;
    // SAFETY: sizing query with null buffer and zero length.
    unsafe {
        GetTokenInformation(token, TOKEN_USER_CLASS, std::ptr::null_mut(), 0, &raw mut needed);
    }
    if needed == 0 {
        close_if_valid(token);
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0u8; needed as usize];
    // SAFETY: `buf` has `needed` bytes for `TOKEN_USER`.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TOKEN_USER_CLASS,
            buf.as_mut_ptr().cast(),
            needed,
            &raw mut needed,
        )
    };
    close_if_valid(token);
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(buf)
}

pub(super) fn token_user_sid(buf: &[u8]) -> io::Result<*mut c_void> {
    if buf.len() < size_of::<*mut c_void>() {
        return Err(io::Error::other("invalid TOKEN_USER buffer"));
    }
    // SAFETY: `TOKEN_USER` starts with `SID_AND_ATTRIBUTES { Sid: PSID, ... }`.
    let sid = unsafe { buf.as_ptr().cast::<*mut c_void>().read_unaligned() };
    if sid.is_null() {
        return Err(io::Error::other("missing process user SID"));
    }
    Ok(sid)
}

fn current_user_sid_string() -> io::Result<String> {
    let buf = current_user_token_buf()?;
    let sid = token_user_sid(&buf)?;
    let mut wide: *mut u16 = std::ptr::null_mut();
    // SAFETY: `sid` points into live `buf`; `ConvertSidToStringSidW` allocates `wide`.
    if unsafe { ConvertSidToStringSidW(sid, &raw mut wide) } == 0 || wide.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut len = 0usize;
    // SAFETY: `wide` is NUL-terminated UTF-16 allocated by Windows.
    while unsafe { *wide.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `wide` holds `len` UTF-16 code units.
    let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(wide, len) });
    // SAFETY: `wide` was allocated with LocalAlloc by ConvertSidToStringSidW.
    unsafe {
        LocalFree(wide.cast());
    }
    Ok(text)
}

pub(super) fn build_user_only_sd(is_dir: bool) -> io::Result<LocalSd> {
    let sid = current_user_sid_string()?;
    let sddl = if is_dir {
        format!("D:P(A;OICI;FA;;;{sid})")
    } else {
        format!("D:P(A;;FA;;;{sid})")
    };
    let wide = wide_str(&sddl);
    let mut sd: *mut c_void = std::ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated SDDL; Windows allocates `sd`.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            SDDL_REVISION_1,
            &raw mut sd,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 || sd.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(LocalSd(sd))
}

pub(super) fn verify_dacl_aces(
    sd: *mut c_void,
    dacl: *mut c_void,
    user_sid: *mut c_void,
) -> Option<()> {
    let (mut control, mut revision) = (0u16, 0u32);
    // SAFETY: `sd` is a valid security descriptor owned by the caller.
    if unsafe { GetSecurityDescriptorControl(sd, &raw mut control, &raw mut revision) } == 0 {
        return None;
    }
    if control & (SE_DACL_PRESENT | SE_DACL_PROTECTED) != (SE_DACL_PRESENT | SE_DACL_PROTECTED) {
        return None;
    }
    let mut size_info = AclSizeInformation {
        ace_count: 0,
        acl_bytes_in_use: 0,
        acl_bytes_free: 0,
    };
    // SAFETY: `dacl` is valid and `size_info` matches `ACL_SIZE_INFORMATION`.
    let ok = unsafe {
        GetAclInformation(
            dacl,
            (&raw mut size_info).cast(),
            size_of::<AclSizeInformation>() as u32,
            ACL_SIZE_INFORMATION_CLASS,
        )
    };
    if ok == 0 || size_info.ace_count == 0 {
        return None;
    }
    for index in 0..size_info.ace_count {
        let mut ace: *mut c_void = std::ptr::null_mut();
        // SAFETY: `index < ace_count` on valid `dacl`.
        if unsafe { GetAce(dacl, index, &raw mut ace) } == 0 || ace.is_null() {
            return None;
        }
        // SAFETY: every ACE begins with `ACE_HEADER`.
        let header = unsafe { &*ace.cast::<AceHeader>() };
        if header.ace_type != ACCESS_ALLOWED_ACE_TYPE
            || header.ace_flags & INHERITED_ACE != 0
            || usize::from(header.ace_size) <= 8
        {
            return None;
        }
        // SAFETY: `ACCESS_ALLOWED_ACE` stores its SID starting at byte offset 8.
        let ace_sid = unsafe { ace.cast::<u8>().add(8).cast::<c_void>() };
        if unsafe { EqualSid(ace_sid, user_sid) } == 0 {
            return None;
        }
    }
    Some(())
}
