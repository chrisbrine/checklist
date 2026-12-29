//! Read the facts that recognise a folder after a recreated container and a restart
//! (CL-1027). All of them come from one open descriptor of the folder that admitted the
//! conversation, so a folder that is swapped meanwhile cannot lend its marks.

use checklist_cli_capture::file_scopes::{contained, filesystem_id};
use checklist_client::commands::{Digest, FolderMarks, LastingFolder};
use std::{
    fmt::Write as _,
    fs::File,
    io,
    mem::{MaybeUninit, size_of},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::Path,
};

const MACHINE_ID: &str = "/etc/machine-id";
/// `MAX_HANDLE_SZ` of the kernel.
const HANDLE_BYTES: usize = 128;

/// The lasting identity of the folder `path` below the process root `root`. `None` when it
/// is not the folder with the device and inode `identity` any more. A file system without
/// marks gives none; the binding then lasts only as long as the container.
pub fn read(
    root: &Path,
    (path, identity): (&str, (u64, u64)),
    service: &str,
) -> io::Result<Option<LastingFolder>> {
    let folder = File::from(contained::open_dir(root, path)?);
    let metadata = folder.metadata()?;
    if (metadata.dev(), metadata.ino()) != identity {
        return Ok(None);
    }
    let marks = marks(&folder, Path::new(MACHINE_ID)).inspect_err(|error| {
        eprintln!("checklist-container-host: no lasting identity for {path}: {error}");
    });
    Ok(Some(LastingFolder {
        service: service.to_owned(),
        marks: marks.ok(),
    }))
}

fn marks(folder: &File, machine_id: &Path) -> io::Result<FolderMarks> {
    Ok(FolderMarks {
        host: host(machine_id)?,
        filesystem: filesystem_id(folder)?,
        handle: handle(folder)?,
        born: born(folder)?,
    })
}

/// The folder's birth time. `Metadata::created` cannot read it in the release build, which
/// uses musl, so this asks the kernel itself.
fn born(folder: &File) -> io::Result<(i64, u32)> {
    let mut data = MaybeUninit::<libc::statx>::uninit();
    // SAFETY: the empty name selects the open folder; statx fills its output on success.
    let result = unsafe {
        libc::statx(
            folder.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH,
            libc::STATX_BTIME,
            data.as_mut_ptr(),
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel initialized the structure on successful return.
    let data = unsafe { data.assume_init() };
    if data.stx_mask & libc::STATX_BTIME == 0 || data.stx_btime.tv_sec <= 0 {
        return Err(io::Error::other("the folder has no birth time"));
    }
    Ok((data.stx_btime.tv_sec, data.stx_btime.tv_nsec))
}

/// The machine ID is private to the host, so only its digest leaves.
fn host(machine_id: &Path) -> io::Result<Digest> {
    let id = std::fs::read_to_string(machine_id)?;
    let id = id.trim_end();
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("the machine ID is not valid"));
    }
    Ok(Digest::hash(
        format!("checklist-container-host-v1|{id}").as_bytes(),
    ))
}

#[repr(C)]
struct Handle {
    head: libc::file_handle,
    bytes: [u8; HANDLE_BYTES],
}

/// The kernel's lasting handle of an open folder: its type, inode and generation.
fn handle(folder: &File) -> io::Result<String> {
    // SAFETY: all-zero is a valid handle; the kernel reads only the size set below.
    let mut handle: Handle = unsafe { std::mem::zeroed() };
    handle.head.handle_bytes = u32::try_from(HANDLE_BYTES).map_err(io::Error::other)?;
    let mut mount = 0;
    // SAFETY: the empty name selects the open folder. The kernel writes at most
    // `handle_bytes` bytes after the header, which is the size of `bytes`.
    let result = unsafe {
        libc::name_to_handle_at(
            folder.as_raw_fd(),
            c"".as_ptr(),
            (&raw mut handle).cast(),
            &raw mut mount,
            libc::AT_EMPTY_PATH,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    let length = usize::try_from(handle.head.handle_bytes).map_err(io::Error::other)?;
    let bytes = handle.bytes.get(..length).filter(|bytes| !bytes.is_empty());
    let bytes = bytes.ok_or_else(|| io::Error::other("the folder has no handle"))?;
    let mut text = format!("{:x}:", handle.head.handle_type);
    for byte in bytes {
        write!(text, "{byte:02x}").map_err(io::Error::other)?;
    }
    Ok(text)
}

const _: () = assert!(size_of::<Handle>() == size_of::<libc::file_handle>() + HANDLE_BYTES);

#[cfg(test)]
mod tests;
