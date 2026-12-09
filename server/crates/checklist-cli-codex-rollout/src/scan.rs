//! Streaming backward scan and concurrent-append checks for Codex rollouts.

use crate::{CHUNK, MAX_SCAN, MISMATCH, Refusal, TURN_MARKER, UNPROVEN, payload, record_type};
use serde::Deserialize;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    time::Instant,
};

pub(crate) fn match_workspace(
    file: &mut File,
    length: u64,
    session_cwd: &str,
    workspace: &str,
    deadline: Instant,
) -> Result<(), Refusal> {
    if length == 0 {
        return Err(UNPROVEN);
    }
    let floor = length.saturating_sub(MAX_SCAN);
    let mut cursor = length;
    let mut carry = Vec::new();
    let mut seen_newline = false;
    while cursor > floor {
        if Instant::now() >= deadline {
            return Err(UNPROVEN);
        }
        let start = cursor.saturating_sub(CHUNK).max(floor);
        let chunk = read_range(file, start, cursor - start)?;
        if let Some(result) = scan_chunk(&chunk, &mut carry, &mut seen_newline, start == 0, workspace) {
            return result;
        }
        cursor = start;
    }
    if !seen_newline || floor != 0 {
        return Err(UNPROVEN);
    }
    (session_cwd == workspace).then_some(()).ok_or(MISMATCH)
}

pub(crate) fn check_appended(
    file: &mut File,
    old_len: u64,
    new_len: u64,
    workspace: &str,
    deadline: Instant,
) -> Result<(), Refusal> {
    if new_len - old_len > MAX_SCAN {
        return Err(UNPROVEN);
    }
    let floor = old_len.saturating_sub(CHUNK);
    let mut cursor = new_len;
    let mut carry = Vec::new();
    let mut seen_newline = false;
    while cursor > floor {
        if Instant::now() >= deadline {
            return Err(UNPROVEN);
        }
        if cursor <= old_len && !seen_newline {
            return Ok(());
        }
        let start = cursor.saturating_sub(CHUNK).max(floor);
        let chunk = read_range(file, start, cursor - start)?;
        if let Some(result) =
            scan_appended_chunk(&chunk, start, old_len, &mut carry, &mut seen_newline, workspace)
        {
            return result;
        }
        cursor = start;
    }
    if seen_newline { Err(UNPROVEN) } else { Ok(()) }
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
    carry: &mut Vec<u8>,
    seen_newline: &mut bool,
    at_start: bool,
    workspace: &str,
) -> Option<Result<(), Refusal>> {
    let mut end = chunk.len();
    while let Some(pos) = chunk[..end].iter().rposition(|&byte| byte == b'\n') {
        let piece = &chunk[pos + 1..end];
        if *seen_newline {
            if let Some(result) = check_line(piece, carry, workspace) {
                return Some(result);
            }
        } else {
            // Skip any trailing incomplete line being concurrently appended at EOF.
            *seen_newline = true;
            carry.clear();
        }
        end = pos;
    }
    if at_start && *seen_newline {
        return check_line(&chunk[..end], carry, workspace);
    }
    if *seen_newline {
        return prepend_carry(carry, &chunk[..end]);
    }
    None
}

fn scan_appended_chunk(
    chunk: &[u8],
    start: u64,
    old_len: u64,
    carry: &mut Vec<u8>,
    seen_newline: &mut bool,
    workspace: &str,
) -> Option<Result<(), Refusal>> {
    let mut end = chunk.len();
    while let Some(pos) = chunk[..end].iter().rposition(|&byte| byte == b'\n') {
        let abs_pos = start + pos as u64;
        if let Some(done) = handle_appended_nl(
            &chunk[pos + 1..end],
            abs_pos,
            old_len,
            carry,
            seen_newline,
            workspace,
        ) {
            return Some(done);
        }
        end = pos;
    }
    if start == 0 && *seen_newline {
        return Some(check_line(&chunk[..end], carry, workspace).unwrap_or(Ok(())));
    }
    if *seen_newline {
        return prepend_carry(carry, &chunk[..end]);
    }
    None
}

fn handle_appended_nl(
    piece: &[u8],
    abs_pos: u64,
    old_len: u64,
    carry: &mut Vec<u8>,
    seen_newline: &mut bool,
    workspace: &str,
) -> Option<Result<(), Refusal>> {
    if !*seen_newline {
        if abs_pos < old_len {
            return Some(Ok(()));
        }
        *seen_newline = true;
        carry.clear();
        return None;
    }
    if let Some(result) = check_line(piece, carry, workspace) {
        return Some(result);
    }
    (abs_pos < old_len).then_some(Ok(()))
}

fn check_line(head: &[u8], carry: &mut Vec<u8>, workspace: &str) -> Option<Result<(), Refusal>> {
    if carry.is_empty() {
        return inspect_line(head, workspace);
    }
    let mut full = Vec::with_capacity(head.len() + carry.len());
    full.extend_from_slice(head);
    full.extend_from_slice(carry);
    carry.clear();
    inspect_line(&full, workspace)
}

fn prepend_carry(carry: &mut Vec<u8>, prefix: &[u8]) -> Option<Result<(), Refusal>> {
    if prefix.len() + carry.len() > MAX_SCAN as usize {
        return Some(Err(UNPROVEN));
    }
    let mut combined = Vec::with_capacity(prefix.len() + carry.len());
    combined.extend_from_slice(prefix);
    combined.extend_from_slice(carry);
    *carry = combined;
    None
}

fn inspect_line(line: &[u8], workspace: &str) -> Option<Result<(), Refusal>> {
    if line.is_empty() || !contains_bytes(line, TURN_MARKER) {
        return None;
    }
    match record_type(line) {
        Ok("turn_context") => Some(turn_matches(line, workspace)),
        Ok(_) => None,
        Err(error) => Some(Err(error)),
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

#[derive(Deserialize)]
struct Turn {
    cwd: String,
}

fn turn_matches(line: &[u8], workspace: &str) -> Result<(), Refusal> {
    let turn: Turn = payload(line)?;
    (turn.cwd == workspace).then_some(()).ok_or(MISMATCH)
}
