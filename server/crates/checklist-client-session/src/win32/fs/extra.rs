//! Higher-level Windows file helpers (ADS provenance, fingerprints, contained opens).

use super::{file_info, final_path, open_beneath_no_reparse, open_nofollow};
use std::{
    ffi::OsString,
    fs::{File, Metadata, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};

fn ads_path(file: &File, stream: &str) -> io::Result<OsString> {
    let mut path = final_path(file)?.into_os_string();
    path.push(":");
    path.push(stream);
    Ok(path)
}

/// Write an NTFS Alternate Data Stream while preserving the file's `last_write_time`.
pub fn write_ads_preserving_mtime(file: &File, stream: &str, bytes: &[u8]) -> io::Result<()> {
    let modified_before = file.metadata()?.modified()?;
    let ads = ads_path(file, stream)?;
    {
        let mut handle = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(ads)?;
        handle.write_all(bytes)?;
        handle.flush()?;
    }
    file.set_modified(modified_before)
}

/// Read an NTFS Alternate Data Stream into `buffer`, returning `Ok(None)` if absent or oversized.
pub fn read_ads(file: &File, stream: &str, buffer: &mut [u8]) -> io::Result<Option<usize>> {
    let ads = ads_path(file, stream)?;
    let mut handle = match File::open(ads) {
        Ok(h) => h,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) if matches!(err.raw_os_error(), Some(50 | 123)) => return Ok(None),
        Err(err) => return Err(err),
    };
    let mut total = 0usize;
    while total < buffer.len() {
        let n = handle.read(&mut buffer[total..])?;
        if n == 0 {
            return Ok(Some(total));
        }
        total += n;
    }
    let mut extra = [0u8; 1];
    if handle.read(&mut extra)? > 0 {
        return Ok(None);
    }
    Ok(Some(total))
}

/// Open a regular, single-link file beneath `dir` without following reparse points.
pub fn open_regular_beneath(dir: &File, relative: &str) -> io::Result<(File, Metadata)> {
    let (source, info) = open_beneath_no_reparse(dir, relative, true, false)?;
    if !info.is_regular_file() || info.links != 1 {
        return Err(io::Error::other("FILE_ACCESS_REQUIRED"));
    }
    let meta = source.metadata()?;
    Ok((source, meta))
}

/// Stable 9-field handle fingerprint matching Unix `(dev, ino, size, nlink, mode, mtime, ctime)`.
pub fn file_fingerprint(file: &File) -> io::Result<[i128; 9]> {
    let info = file_info(file)?;
    Ok([
        info.volume_serial.into(),
        info.file_index.into(),
        info.size.into(),
        info.links.into(),
        info.attributes.into(),
        info.mtime.0.into(),
        info.mtime.1.into(),
        info.ctime.0.into(),
        info.ctime.1.into(),
    ])
}

/// Read `((volume_serial, file_index), links)` for `path` without following reparse points.
pub fn path_identity_and_links(path: &Path) -> io::Result<((u64, u64), u64)> {
    let file = open_nofollow(path, false)?;
    let info = file_info(&file)?;
    Ok(((info.volume_serial, info.file_index), info.links))
}
