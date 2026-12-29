//! Read the facts that recognise a folder after a recreated container and a restart
//! (CL-1027). All of them come from one open descriptor of the folder that admitted the
//! conversation, so a folder that is swapped meanwhile cannot lend its marks.

use checklist_cli_capture::file_scopes::{contained, filesystem_id};
use checklist_client::commands::{Digest, FolderMarks, LastingFolder};
use std::{
    fmt::Write as _,
    fs::File,
    io,
    mem::size_of,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::Path,
    time::UNIX_EPOCH,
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
    let born = folder.metadata()?.created()?;
    let born = born.duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
    Ok(FolderMarks {
        host: host(machine_id)?,
        filesystem: filesystem_id(folder)?,
        handle: handle(folder)?,
        born: (
            born.as_secs().try_into().map_err(io::Error::other)?,
            born.subsec_nanos(),
        ),
    })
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
