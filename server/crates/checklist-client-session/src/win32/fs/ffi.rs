//! Win32 kernel32 FFI bindings and low-level handle metadata helpers.

use super::super::{CloseHandle, Handle, INVALID_HANDLE};
use std::{ffi::c_void, io};

pub(super) const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
pub(super) const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x0000_0100;
pub(super) const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
pub(super) const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
pub(super) const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
pub(super) const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
pub(super) const FILE_TYPE_DISK: u32 = 0x0001;
pub(super) const CREATE_NEW: u32 = 1;
pub(super) const OPEN_EXISTING: u32 = 3;
pub(super) const GENERIC_READ: u32 = 0x8000_0000;
pub(super) const GENERIC_WRITE: u32 = 0x4000_0000;
pub(super) const READ_CONTROL: u32 = 0x0002_0000;
pub(super) const FILE_SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
pub(super) const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
const FILE_ATTRIBUTE_TAG_INFO_CLASS: i32 = 9;
const WINDOWS_TO_UNIX_TICKS: i128 = 116_444_736_000_000_000;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct FileTime {
    pub(super) low: u32,
    pub(super) high: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct ByHandleFileInformation {
    pub(super) file_attributes: u32,
    pub(super) creation_time: FileTime,
    pub(super) last_access_time: FileTime,
    pub(super) last_write_time: FileTime,
    pub(super) volume_serial_number: u32,
    pub(super) file_size_high: u32,
    pub(super) file_size_low: u32,
    pub(super) number_of_links: u32,
    pub(super) file_index_high: u32,
    pub(super) file_index_low: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FileAttributeTagInfo {
    file_attributes: u32,
    reparse_tag: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    pub(super) fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
    pub(super) fn GetFileInformationByHandle(
        handle: Handle,
        info: *mut ByHandleFileInformation,
    ) -> i32;
    fn GetFileInformationByHandleEx(
        handle: Handle,
        class: i32,
        info: *mut c_void,
        size: u32,
    ) -> i32;
    pub(super) fn GetFileType(handle: Handle) -> u32;
    pub(super) fn GetFinalPathNameByHandleW(
        handle: Handle,
        path: *mut u16,
        len: u32,
        flags: u32,
    ) -> u32;
}

pub(super) fn read_reparse_tag(handle: Handle) -> io::Result<u32> {
    let mut tag = FileAttributeTagInfo::default();
    // SAFETY: `handle` is open and `tag` matches `FILE_ATTRIBUTE_TAG_INFO`.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FILE_ATTRIBUTE_TAG_INFO_CLASS,
            (&raw mut tag).cast(),
            size_of::<FileAttributeTagInfo>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(tag.reparse_tag)
}

pub(super) fn filetime_to_unix(ft: FileTime) -> (i64, i64) {
    let ticks = ((u64::from(ft.high) << 32) | u64::from(ft.low)) as i128;
    let rel = ticks - WINDOWS_TO_UNIX_TICKS;
    (
        rel.div_euclid(10_000_000) as i64,
        (rel.rem_euclid(10_000_000) * 100) as i64,
    )
}

pub(crate) fn close_if_valid(handle: Handle) {
    if !handle.is_null() && handle != INVALID_HANDLE {
        // SAFETY: caller relinquishes ownership of `handle`.
        unsafe {
            CloseHandle(handle);
        }
    }
}
