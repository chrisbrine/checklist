//! Local file safety, symlink rejection, observation stamping, and streaming
//! SHA-256 verification for native Finder media intake (`L349`).
use crate::platform::owner;
use anyhow::{Context, Result, ensure};
use checklist_client_session::file_observation::{EntryKind, FileObservation};
use checklist_domain::identity::Digest;
use ring::digest::{Context as HashContext, SHA256};
use serde_json::json;
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

pub(crate) const MAX_FILES: usize = 2_048;
const MAX_FILE_BYTES: u64 = 500 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;
const HASH_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct InspectedFile {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub sha256: String,
    stamp: Digest,
}

pub(crate) fn inspect_files(paths: &[PathBuf]) -> Result<Vec<InspectedFile>> {
    ensure!(
        !paths.is_empty() && paths.len() <= MAX_FILES,
        "invalid media file count"
    );
    let mut total: u64 = 0;
    let mut inspected = Vec::with_capacity(paths.len());
    for path in paths {
        let entry = inspect_one(path)?;
        total = total
            .checked_add(entry.size)
            .context("media selection size overflow")?;
        ensure!(total <= MAX_TOTAL_BYTES, "media selection exceeds 1 GiB");
        inspected.push(entry);
    }
    Ok(inspected)
}

fn inspect_one(path: &Path) -> Result<InspectedFile> {
    let name = safe_basename(path)?;
    reject_symlinks(path)?;
    let mut file = owner::open_item(path).context("unreadable media file")?;
    let (size, stamp) = observe_regular(&file)?;
    let sha256 = hash_file(&mut file, size)?;
    Ok(InspectedFile {
        path: path.to_path_buf(),
        name,
        size,
        sha256,
        stamp,
    })
}

pub(crate) fn read_verified_bytes(entry: &InspectedFile) -> Result<Vec<u8>> {
    reject_symlinks(&entry.path)?;
    let file = owner::open_item(&entry.path).context("file disappeared")?;
    let (size, stamp) = observe_regular(&file)?;
    ensure!(size == entry.size && stamp == entry.stamp, "file changed");
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(size + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == size, "file length changed");
    let digest = Digest::hash(&bytes).to_string();
    ensure!(digest == entry.sha256, "file digest changed");
    Ok(bytes)
}

fn safe_basename(path: &Path) -> Result<String> {
    ensure!(
        path.is_absolute() && path.to_str().is_some(),
        "invalid path"
    );
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .context("missing basename")?
        .to_owned();
    ensure!(
        !name.trim().is_empty()
            && name.len() <= 255
            && !matches!(name.as_str(), "." | "..")
            && !name.contains(['/', '\\'])
            && !name.chars().any(char::is_control),
        "invalid filename"
    );
    crate::runtime::check_public(&json!(name))?;
    Ok(name)
}

fn reject_symlinks(path: &Path) -> Result<()> {
    for part in path.ancestors() {
        let meta = part.symlink_metadata().context("unreadable path")?;
        ensure!(!meta.is_symlink(), "symbolic links are not permitted");
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            ensure!(meta.file_attributes() & 0x400 == 0, "reparse point refused");
        }
    }
    Ok(())
}

fn observe_regular(file: &File) -> Result<(u64, Digest)> {
    let info = FileObservation::from_file(file)?;
    ensure!(
        info.kind() == EntryKind::File && info.inode != 0 && info.size <= MAX_FILE_BYTES,
        "unsupported media file"
    );
    let stamp = Digest::canonical(&(
        info.device.to_string(),
        info.inode.to_string(),
        info.mode,
        info.size,
        info.mtime,
        info.ctime,
    ))?;
    Ok((info.size, stamp))
}

fn hash_file(file: &mut File, expected_size: u64) -> Result<String> {
    let mut ctx = HashContext::new(&SHA256);
    let mut buf = [0u8; HASH_CHUNK_BYTES];
    let mut read_total: u64 = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        read_total = read_total.checked_add(n as u64).context("read overflow")?;
        ensure!(read_total <= expected_size, "file grew during read");
        ctx.update(&buf[..n]);
    }
    ensure!(read_total == expected_size, "file truncated during read");
    Ok(hex_lower(ctx.finish().as_ref()))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
