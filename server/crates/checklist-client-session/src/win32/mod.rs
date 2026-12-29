//! Windows NTFS containment, reparse-point checks, user-only DACL, and DPAPI helpers.

pub mod dacl;
pub mod dpapi;
pub mod fs;
pub mod git;

#[cfg(test)]
mod tests;

use std::ffi::c_void;

pub(crate) type Handle = *mut c_void;
pub(crate) const INVALID_HANDLE: Handle = (-1isize) as Handle;

#[link(name = "kernel32")]
unsafe extern "system" {
    pub(crate) fn CloseHandle(handle: Handle) -> i32;
    pub(crate) fn LocalFree(mem: *mut c_void) -> *mut c_void;
}

pub(crate) fn wide_null(value: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    value.encode_wide().chain(std::iter::once(0)).collect()
}

pub(crate) fn wide_str(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}
