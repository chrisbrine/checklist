//! Streaming file verification, zero-copy hashing, and verified range inspection.

use super::{
    InspectOutcome, InspectSpec, MAX_INSPECT_RANGE_BYTES, WorkspaceHashResult,
    normalize_relative_path, open_regular_beneath, refused,
};
use ring::digest::{Context, SHA256};
use std::{
    fs::{File, Metadata},
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
};

const CHUNK_BYTES: usize = 64 * 1024;

fn ensure_unchanged(source: &File, expected_fp: [i128; 9]) -> io::Result<()> {
    if fingerprint(&source.metadata()?) != expected_fp {
        return Err(refused("SOURCE_CHANGED"));
    }
    Ok(())
}

fn stream_verified(
    mut source: &File,
    expected: &Metadata,
    live: impl Fn() -> io::Result<()>,
    mut on_chunk: impl FnMut(u64, &[u8]) -> io::Result<()>,
) -> io::Result<(u64, String)> {
    let expected_fp = fingerprint(expected);
    ensure_unchanged(source, expected_fp)?;
    let (mut hash, mut chunk, mut pos) = (Context::new(&SHA256), vec![0_u8; CHUNK_BYTES], 0_u64);
    loop {
        live()?;
        let read = source.read(&mut chunk)?;
        if read == 0 { break; }
        let next = pos + read as u64;
        if next > expected.len() { return Err(refused("SOURCE_CHANGED")); }
        hash.update(&chunk[..read]);
        on_chunk(pos, &chunk[..read])?;
        pos = next;
    }
    if pos != expected.len() { return Err(refused("SOURCE_CHANGED")); }
    ensure_unchanged(source, expected_fp)?;
    Ok((pos, hex_digest(hash.finish().as_ref())))
}

pub fn copy_verified(
    source: &File,
    expected: &Metadata,
    destination: &mut File,
    live: impl Fn() -> io::Result<()>,
) -> io::Result<(u64, String)> {
    stream_verified(source, expected, live, |_, data| destination.write_all(data))
}

pub fn stage_file_from_dir(
    dir: &File,
    relative: &str,
    limit: u64,
    destination: &mut File,
    live: impl Fn() -> io::Result<()>,
) -> io::Result<(u64, String)> {
    let rel = normalize_relative_path(relative)?;
    let (source, expected) = open_regular_beneath(dir, &rel)?;
    if expected.len() > limit { return Err(refused("FILE_TOO_LARGE")); }
    copy_verified(&source, &expected, destination, live)
}

pub fn hash_file_from_dir(
    dir: &File,
    relative: &str,
    live: impl Fn() -> io::Result<()>,
) -> io::Result<WorkspaceHashResult> {
    let rel = normalize_relative_path(relative)?;
    let (source, expected) = open_regular_beneath(dir, &rel)?;
    let (mut head, mut head_len) = ([0_u8; 16], 0_usize);
    let (size, sha256) = stream_verified(&source, &expected, live, |_, data| {
        if head_len < head.len() {
            let take = (head.len() - head_len).min(data.len());
            head[head_len..head_len + take].copy_from_slice(&data[..take]);
            head_len += take;
        }
        Ok(())
    })?;
    Ok(WorkspaceHashResult {
        evidence_class: classify_evidence(&rel, &head[..head_len]),
        relative_path: rel, size, sha256,
    })
}

pub fn inspect_file_from_dir(
    dir: &File,
    spec: &InspectSpec<'_>,
    destination: &mut impl Write,
    live: impl Fn() -> io::Result<()>,
) -> io::Result<InspectOutcome> {
    let rel = normalize_relative_path(spec.relative_path)?;
    let end = spec.offset.checked_add(spec.length)
        .filter(|&e| spec.length <= MAX_INSPECT_RANGE_BYTES && e <= spec.expected_size)
        .ok_or_else(|| refused("INVALID_INPUT"))?;
    let (source, expected) = match open_regular_beneath(dir, &rel) {
        Ok(opened) => opened,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(InspectOutcome::Missing { relative_path: rel }),
        Err(err) => return Err(err),
    };
    let mut range_hash = Context::new(&SHA256);
    let (actual_size, actual_sha256) = stream_verified(&source, &expected, live, |pos, data| {
        let chunk_end = pos + data.len() as u64;
        if chunk_end <= spec.offset || pos >= end { return Ok(()); }
        let slice = &data[spec.offset.saturating_sub(pos) as usize..(end.min(chunk_end) - pos) as usize];
        range_hash.update(slice);
        destination.write_all(slice)
    })?;
    if actual_size != spec.expected_size || actual_sha256 != spec.expected_sha256 {
        return Ok(InspectOutcome::Changed {
            relative_path: rel, expected_size: spec.expected_size, actual_size,
            expected_sha256: spec.expected_sha256.to_owned(), actual_sha256,
        });
    }
    Ok(InspectOutcome::Verified {
        relative_path: rel, size: actual_size, sha256: actual_sha256,
        offset: spec.offset, length: spec.length, range_sha256: hex_digest(range_hash.finish().as_ref()),
    })
}

fn fingerprint(seen: &Metadata) -> [i128; 9] {
    [
        seen.dev().into(), seen.ino().into(), seen.len().into(), seen.nlink().into(),
        seen.mode().into(), seen.mtime().into(), seen.mtime_nsec().into(),
        seen.ctime().into(), seen.ctime_nsec().into(),
    ]
}

fn hex_digest(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn classify_evidence(path: &str, head: &[u8]) -> Option<String> {
    let img = head.starts_with(b"\x89PNG\r\n\x1a\n") || head.starts_with(b"\xff\xd8")
        || (head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WEBP");
    if img { return Some("image".into()); }
    let lower = path.to_ascii_lowercase();
    [".txt", ".md", ".log", ".json", ".csv", ".xml", ".yaml", ".yml", ".toml"]
        .iter().any(|ext| lower.ends_with(ext)).then(|| "text_record".into())
}
