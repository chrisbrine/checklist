//! Streaming backward scan and concurrent-append checks for Codex rollouts.

use crate::{CHUNK, MAX_SCAN, MISMATCH, Refusal, TURN_MARKER, UNPROVEN};
use crate::{
    records::parse_turn_cwd,
    scope::{WorkspaceScope, in_scope},
};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    time::Instant,
};

/// Chunked reverse line buffer: avoids quadratic `O(L^2)` copying on multi-chunk lines.
#[derive(Default)]
struct Carry {
    chunks: Vec<Vec<u8>>,
    len: usize,
}

impl Carry {
    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn clear(&mut self) {
        self.chunks.clear();
        self.len = 0;
    }

    fn prepend(&mut self, prefix: &[u8]) -> Result<(), Refusal> {
        if prefix.len() + self.len > MAX_SCAN as usize {
            return Err(UNPROVEN);
        }
        if !prefix.is_empty() {
            self.chunks.push(prefix.to_vec());
            self.len += prefix.len();
        }
        Ok(())
    }

    fn take_with_head(&mut self, head: &[u8]) -> Vec<u8> {
        let mut full = Vec::with_capacity(head.len() + self.len);
        full.extend_from_slice(head);
        for chunk in self.chunks.iter().rev() {
            full.extend_from_slice(chunk);
        }
        self.clear();
        full
    }
}

pub(crate) fn resolve_workspace(
    file: &mut File,
    length: u64,
    session_cwd: &str,
    deadline: Instant,
) -> Result<String, Refusal> {
    if length == 0 {
        return Err(UNPROVEN);
    }
    let floor = length.saturating_sub(MAX_SCAN);
    let mut cursor = length;
    let mut carry = Carry::default();
    let mut seen_newline = false;
    while cursor > floor {
        if Instant::now() >= deadline {
            return Err(UNPROVEN);
        }
        let start = cursor.saturating_sub(CHUNK).max(floor);
        let chunk = read_range(file, start, cursor - start)?;
        if let Some(result) = scan_chunk(&chunk, &mut carry, &mut seen_newline, start == 0) {
            return result;
        }
        cursor = start;
    }
    if !seen_newline || floor != 0 {
        return Err(UNPROVEN);
    }
    Ok(session_cwd.to_owned())
}

pub(crate) fn check_appended_cwd(
    file: &mut File,
    old_len: u64,
    new_len: u64,
    scope: WorkspaceScope<'_>,
    deadline: Instant,
) -> Result<Option<String>, Refusal> {
    if new_len - old_len > MAX_SCAN {
        return Err(UNPROVEN);
    }
    let floor = new_len.saturating_sub(MAX_SCAN);
    let mut cursor = new_len;
    let mut carry = Carry::default();
    let mut seen_newline = false;
    while cursor > floor {
        if Instant::now() >= deadline {
            return Err(UNPROVEN);
        }
        if cursor <= old_len && !seen_newline {
            return Ok(None);
        }
        let start = cursor.saturating_sub(CHUNK).max(floor);
        let chunk = read_range(file, start, cursor - start)?;
        if let Some(result) =
            scan_appended_chunk(&chunk, start, old_len, &mut carry, &mut seen_newline, scope)
        {
            return result;
        }
        cursor = start;
    }
    if seen_newline {
        Err(UNPROVEN)
    } else {
        Ok(None)
    }
}

#[cfg(test)]
pub(crate) fn check_appended(
    file: &mut File,
    old_len: u64,
    new_len: u64,
    scope: WorkspaceScope<'_>,
    deadline: Instant,
) -> Result<(), Refusal> {
    check_appended_cwd(file, old_len, new_len, scope, deadline).map(|_| ())
}

fn read_range(file: &mut File, start: u64, len: u64) -> Result<Vec<u8>, Refusal> {
    file.seek(SeekFrom::Start(start)).map_err(|_| UNPROVEN)?;
    let mut bytes = Vec::with_capacity(len as usize);
    file.by_ref()
        .take(len)
        .read_to_end(&mut bytes)
        .map_err(|_| UNPROVEN)?;
    if bytes.len() as u64 != len {
        return Err(UNPROVEN);
    }
    Ok(bytes)
}

fn scan_chunk(
    chunk: &[u8],
    carry: &mut Carry,
    seen_newline: &mut bool,
    at_start: bool,
) -> Option<Result<String, Refusal>> {
    let mut end = chunk.len();
    while let Some(pos) = chunk[..end].iter().rposition(|&byte| byte == b'\n') {
        let piece = &chunk[pos + 1..end];
        if *seen_newline && let Some(result) = check_line_cwd(piece, carry) {
            return Some(result);
        }
        if !*seen_newline {
            // Skip any trailing incomplete line being concurrently appended at EOF.
            *seen_newline = true;
            carry.clear();
        }
        end = pos;
    }
    if at_start && *seen_newline {
        return check_line_cwd(&chunk[..end], carry);
    }
    if *seen_newline {
        return carry.prepend(&chunk[..end]).err().map(Err);
    }
    None
}

fn scan_appended_chunk(
    chunk: &[u8],
    start: u64,
    old_len: u64,
    carry: &mut Carry,
    seen_newline: &mut bool,
    scope: WorkspaceScope<'_>,
) -> Option<Result<Option<String>, Refusal>> {
    let mut end = chunk.len();
    while let Some(pos) = chunk[..end].iter().rposition(|&byte| byte == b'\n') {
        let abs_pos = start + pos as u64;
        if let Some(done) = handle_appended_nl(
            &chunk[pos + 1..end],
            abs_pos,
            old_len,
            carry,
            seen_newline,
            scope,
        ) {
            return Some(done);
        }
        end = pos;
    }
    if start == 0 && *seen_newline {
        return Some(match check_line_cwd(&chunk[..end], carry) {
            Some(Ok(cwd)) => check_scope(cwd, scope),
            Some(Err(err)) => Err(err),
            None => Ok(None),
        });
    }
    if *seen_newline {
        return carry.prepend(&chunk[..end]).err().map(Err);
    }
    None
}

fn handle_appended_nl(
    piece: &[u8],
    abs_pos: u64,
    old_len: u64,
    carry: &mut Carry,
    seen_newline: &mut bool,
    scope: WorkspaceScope<'_>,
) -> Option<Result<Option<String>, Refusal>> {
    if !*seen_newline {
        if abs_pos < old_len {
            return Some(Ok(None));
        }
        *seen_newline = true;
        carry.clear();
        return None;
    }
    if let Some(result) = check_line_cwd(piece, carry) {
        return Some(result.and_then(|cwd| check_scope(cwd, scope)));
    }
    (abs_pos < old_len).then_some(Ok(None))
}

fn check_scope(cwd: String, scope: WorkspaceScope<'_>) -> Result<Option<String>, Refusal> {
    in_scope(&cwd, scope).then_some(Some(cwd)).ok_or(MISMATCH)
}

fn check_line_cwd(head: &[u8], carry: &mut Carry) -> Option<Result<String, Refusal>> {
    if carry.is_empty() {
        return inspect_line_cwd(head);
    }
    let full = carry.take_with_head(head);
    inspect_line_cwd(&full)
}

fn inspect_line_cwd(line: &[u8]) -> Option<Result<String, Refusal>> {
    if line.is_empty() || !contains_bytes(line, TURN_MARKER) {
        return None;
    }
    match parse_turn_cwd(line) {
        Ok(Some(cwd)) => Some(Ok(cwd)),
        Ok(None) => None,
        Err(error) => Some(Err(error)),
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    let Some((&first, tail)) = needle.split_first() else {
        return false;
    };
    let last_byte = *needle.last().unwrap_or(&first);
    let last_offset = tail.len();
    let Some(max_pos) = haystack.len().checked_sub(needle.len()) else {
        return false;
    };
    let mut idx = 0;
    while let Some(step) = haystack[idx..=max_pos].iter().position(|&b| b == first) {
        let pos = idx + step;
        if haystack[pos + last_offset] == last_byte
            && haystack[pos + 1..pos + needle.len()] == *tail
        {
            return true;
        }
        idx = pos + 1;
        if idx > max_pos {
            break;
        }
    }
    false
}

#[cfg(test)]
mod marker_tests {
    use super::contains_bytes;

    #[test]
    fn fast_marker_search_handles_boundaries_and_overlapping_prefixes() {
        assert!(!contains_bytes(b"turn_contex", b"turn_context"));
        assert!(contains_bytes(b"turn_context", b"turn_context"));
        assert!(contains_bytes(b"ttturn_context!", b"turn_context"));
        assert!(!contains_bytes(b"turn_contenx", b"turn_context"));
        assert!(!contains_bytes(b"anything", b""));
        assert!(contains_bytes(b"xyz", b"z"));
    }
}
