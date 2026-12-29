//! Windows DPAPI user-scoped encryption for private credentials at rest.

use super::LocalFree;
use std::{ffi::c_void, io};

const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x0000_0001;

#[repr(C)]
struct DataBlob {
    cb_data: u32,
    pb_data: *mut u8,
}

#[link(name = "crypt32")]
unsafe extern "system" {
    fn CryptProtectData(
        data_in: *const DataBlob,
        description: *const u16,
        optional_entropy: *const DataBlob,
        reserved: *mut c_void,
        prompt_struct: *mut c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> i32;
    fn CryptUnprotectData(
        data_in: *const DataBlob,
        description_out: *mut *mut u16,
        optional_entropy: *const DataBlob,
        reserved: *mut c_void,
        prompt_struct: *mut c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> i32;
}

fn to_blob(bytes: &[u8]) -> io::Result<DataBlob> {
    let len = u32::try_from(bytes.len()).map_err(|_| io::Error::other("DPAPI payload too large"))?;
    Ok(DataBlob {
        cb_data: len,
        pb_data: bytes.as_ptr().cast_mut(),
    })
}

fn take_and_free(blob: DataBlob, zeroize: bool) -> Vec<u8> {
    if blob.pb_data.is_null() {
        return Vec::new();
    }
    // SAFETY: `blob.pb_data` was allocated by DPAPI with `blob.cb_data` bytes.
    let slice = unsafe { std::slice::from_raw_parts_mut(blob.pb_data, blob.cb_data as usize) };
    let owned = slice.to_vec();
    if zeroize {
        crate::zeroize_bytes(slice);
    }
    // SAFETY: DPAPI allocates `pb_data` with LocalAlloc.
    unsafe {
        LocalFree(blob.pb_data.cast());
    }
    owned
}

fn run_dpapi(
    bytes: &[u8],
    entropy: Option<&[u8]>,
    zeroize: bool,
    call: unsafe fn(*const DataBlob, *const DataBlob, *mut DataBlob) -> i32,
) -> io::Result<Vec<u8>> {
    let input = to_blob(bytes)?;
    let entropy_blob = entropy.map(to_blob).transpose()?;
    let entropy_ptr = entropy_blob
        .as_ref()
        .map_or(std::ptr::null(), |b| &raw const *b);
    let mut output = DataBlob {
        cb_data: 0,
        pb_data: std::ptr::null_mut(),
    };
    // SAFETY: `input` and optional `entropy_blob` stay live through `call`; `output` is writable.
    if unsafe { call(&raw const input, entropy_ptr, &raw mut output) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(take_and_free(output, zeroize))
}

unsafe fn dpapi_protect(
    input: *const DataBlob,
    entropy: *const DataBlob,
    output: *mut DataBlob,
) -> i32 {
    // SAFETY: caller guarantees valid input, optional entropy, and writable output pointers.
    unsafe {
        CryptProtectData(
            input,
            std::ptr::null(),
            entropy,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            output,
        )
    }
}

unsafe fn dpapi_unprotect(
    input: *const DataBlob,
    entropy: *const DataBlob,
    output: *mut DataBlob,
) -> i32 {
    // SAFETY: caller guarantees valid input, optional entropy, and writable output pointers.
    unsafe {
        CryptUnprotectData(
            input,
            std::ptr::null_mut(),
            entropy,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            output,
        )
    }
}

/// Protect credential bytes under the current Windows user's DPAPI key without UI prompts.
pub fn protect_bytes(plaintext: &[u8], entropy: Option<&[u8]>) -> io::Result<Vec<u8>> {
    run_dpapi(plaintext, entropy, false, dpapi_protect)
}

/// Unprotect DPAPI ciphertext under the current Windows user's key, zeroizing the OS buffer.
pub fn unprotect_bytes(ciphertext: &[u8], entropy: Option<&[u8]>) -> io::Result<Vec<u8>> {
    run_dpapi(ciphertext, entropy, true, dpapi_unprotect)
}
