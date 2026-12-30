use super::Channel;
use anyhow::{Result, ensure};
use std::{
    ffi::c_void,
    fs::File,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetNamedPipeHandleState(
        pipe: *mut c_void,
        mode: *const u32,
        count: *const u32,
        timeout: *const u32,
    ) -> i32;
    fn GetNamedPipeServerProcessId(pipe: *mut c_void, pid: *mut u32) -> i32;
    fn OpenProcess(access: u32, inherit: i32, id: u32) -> *mut c_void;
    fn QueryFullProcessImageNameW(
        process: *mut c_void,
        flags: u32,
        path: *mut u16,
        size: *mut u32,
    ) -> i32;
}

pub(super) fn connect(channel: Channel) -> Result<File> {
    // SECURITY_IDENTIFICATION forbids the server from impersonating the owner.
    let stream = File::options()
        .read(true)
        .write(true)
        .security_qos_flags(0x10000)
        .open(format!(r"\\.\pipe\ChecklistMachine-{}", channel.name()))?;
    verify(&stream, channel)?;
    // PIPE_NOWAIT keeps a stopped listener from hanging the desktop indefinitely.
    // SAFETY: the handle is live, the mode is readable and optional values are null.
    ensure!(
        unsafe {
            SetNamedPipeHandleState(
                stream.as_raw_handle(),
                &1,
                std::ptr::null(),
                std::ptr::null(),
            )
        } != 0,
        "cannot bound pipe reads"
    );
    Ok(stream)
}

pub(super) fn verify(stream: &File, _: Channel) -> Result<()> {
    let mut id = 0;
    // SAFETY: the pipe lives throughout this call and id is writable.
    ensure!(
        unsafe { GetNamedPipeServerProcessId(stream.as_raw_handle(), &mut id) } != 0 && id != 0,
        "no machine peer"
    );
    // SAFETY: request only PROCESS_QUERY_LIMITED_INFORMATION for this PID.
    let raw = unsafe { OpenProcess(0x1000, 0, id) };
    ensure!(!raw.is_null(), "missing machine host");
    // SAFETY: OpenProcess returned an owned non-null process handle.
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut path = [0u16; 512];
    let mut len = path.len() as u32;
    // SAFETY: path is a writable UTF-16 buffer of len elements.
    ensure!(
        unsafe {
            QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut len)
        } != 0,
        "unidentified peer"
    );
    ensure!(
        String::from_utf16(&path[..len as usize])?
            .eq_ignore_ascii_case(r"C:\Program Files\ChecklistMachine\checklist.exe"),
        "wrong machine host"
    );
    Ok(())
}

pub(super) fn proposal(stream: &File) -> Result<Vec<u8>> {
    super::read_frame(stream, std::time::Duration::from_millis(250))
}
