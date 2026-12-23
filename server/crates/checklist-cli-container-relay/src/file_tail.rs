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

/// Read the bounded tail of `file` without the part that ends at `checked`. The second value is
/// the end of the last complete line, for the next look (CL-820). A file that is shorter than
/// `checked` was written anew, so its whole tail counts.
pub(crate) fn read_tail_after(file: &mut File, checked: u64) -> io::Result<(Vec<u8>, u64)> {
    let len = file.metadata()?.len();
    let checked = if checked > len { 0 } else { checked };
    let start = checked.max(len.saturating_sub(TAIL));
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    file.take(TAIL).read_to_end(&mut tail)?;
    let lines = tail.iter().rposition(|byte| *byte == b'\n');
    let complete = lines.map_or(0, |end| end + 1);
    Ok((tail, start + complete as u64))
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
