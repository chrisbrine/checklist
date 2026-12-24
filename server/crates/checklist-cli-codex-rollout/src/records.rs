//! Typed Codex rollout records used by the workspace proof.

use super::{HEADER, Refusal, UNPROVEN};
use serde::Deserialize;
use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
};
use uuid::Uuid;

#[derive(Deserialize)]
struct RecordType<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
}

#[derive(Deserialize)]
struct Payload<T> {
    payload: T,
}

#[derive(Deserialize)]
pub(super) struct SessionMeta {
    pub(super) id: Uuid,
    pub(super) cwd: String,
}

pub(super) fn header(file: &File, is_target: bool) -> Result<Option<SessionMeta>, Refusal> {
    let mut line = Vec::new();
    BufReader::new(file.take(HEADER))
        .read_until(b'\n', &mut line)
        .map_err(|_| UNPROVEN)?;
    if !line.ends_with(b"\n") {
        return if is_target { Err(UNPROVEN) } else { Ok(None) };
    }
    if record_type(&line)? != "session_meta" {
        return Err(UNPROVEN);
    }
    payload(&line).map(Some)
}

pub(super) fn record_type(line: &[u8]) -> Result<&str, Refusal> {
    let record: RecordType<'_> = serde_json::from_slice(line).map_err(|_| UNPROVEN)?;
    Ok(record.kind)
}

pub(super) fn payload<'a, T: Deserialize<'a>>(line: &'a [u8]) -> Result<T, Refusal> {
    let record: Payload<T> = serde_json::from_slice(line).map_err(|_| UNPROVEN)?;
    Ok(record.payload)
}
