//! Bounded tail reads for provider transcripts.

use crate::Refusal;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    time::Instant,
};

const TAIL: u64 = 4 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;

/// True when a tail read of a `file_len`-byte file returned the whole file,
/// so its first line is complete rather than cut at the tail boundary.
pub(crate) fn covers_whole_file(file_len: u64, tail: &[u8]) -> bool {
    file_len < TAIL && (tail.len() as u64) < TAIL
}

pub(crate) fn read_tail(file: &mut File) -> io::Result<Vec<u8>> {
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
    let mut tail = Vec::new();
    file.take(TAIL).read_to_end(&mut tail)?;
    Ok(tail)
}

pub(crate) fn read_tail_until(
    file: &mut File,
    deadline: Option<Instant>,
) -> Result<Vec<u8>, Refusal> {
    let len = file.metadata()?.len();
    let want = len.min(TAIL) as usize;
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
    let mut tail = Vec::with_capacity(want);
    let mut buf = [0_u8; CHUNK];
    while tail.len() < want {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            return Err(Refusal::AmbiguousSession);
        }
        let limit = (want - tail.len()).min(CHUNK);
        let read = file.read(&mut buf[..limit])?;
        if deadline.is_some_and(|end| Instant::now() >= end) {
            return Err(Refusal::AmbiguousSession);
        }
        if read == 0 {
            break;
        }
        tail.extend_from_slice(&buf[..read]);
    }
    Ok(tail)
}
