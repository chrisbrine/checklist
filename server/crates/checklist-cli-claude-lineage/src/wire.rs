//! Wire types and bounded JSONL line readers for Claude compaction transcripts (CL-839).

use serde::Deserialize;
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read},
};
use uuid::Uuid;

pub(crate) const BG_COMPACT_TITLE: &str = "T3 Code (background compaction)";
pub(crate) const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EventStamp {
    pub(crate) uuid: String,
    pub(crate) kind: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ForkedFrom {
    pub(crate) session_id: String,
    pub(crate) message_uuid: String,
}

#[derive(Deserialize)]
pub(crate) struct CompactMetadata {
    pub(crate) trigger: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum MsgContent {
    Text(String),
    Other(serde::de::IgnoredAny),
}

#[derive(Deserialize)]
pub(crate) struct MsgWrapper {
    pub(crate) content: Option<MsgContent>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LineFields {
    #[serde(rename = "type")]
    pub(crate) kind: Option<String>,
    pub(crate) subtype: Option<String>,
    pub(crate) uuid: Option<String>,
    pub(crate) parent_uuid: Option<String>,
    pub(crate) logical_parent_uuid: Option<String>,
    pub(crate) session_id: Option<String>,
    pub(crate) is_sidechain: Option<bool>,
    pub(crate) is_compact_summary: Option<bool>,
    pub(crate) is_meta: Option<bool>,
    pub(crate) cwd: Option<String>,
    pub(crate) entrypoint: Option<String>,
    pub(crate) operation: Option<String>,
    pub(crate) content: Option<String>,
    pub(crate) custom_title: Option<String>,
    pub(crate) forked_from: Option<ForkedFrom>,
    pub(crate) compact_metadata: Option<CompactMetadata>,
    pub(crate) message: Option<MsgWrapper>,
}

pub(crate) enum LineRead {
    Eof,
    Line(usize),
    TooLong,
}

pub(crate) fn parse_nonblank(buf: &[u8]) -> Option<Option<LineFields>> {
    (!buf.iter().all(u8::is_ascii_whitespace))
        .then(|| serde_json::from_slice::<LineFields>(buf).ok())
}

pub(crate) fn read_bounded_line(
    reader: &mut BufReader<&mut File>,
    buf: &mut Vec<u8>,
) -> io::Result<LineRead> {
    buf.clear();
    let n = reader
        .take((MAX_LINE_BYTES + 1) as u64)
        .read_until(b'\n', buf)?;
    if n == 0 {
        Ok(LineRead::Eof)
    } else if n > MAX_LINE_BYTES {
        Ok(LineRead::TooLong)
    } else {
        Ok(LineRead::Line(n))
    }
}

pub(crate) fn line_identity_ok(line: &LineFields, expected_sid: &str) -> bool {
    line.is_sidechain != Some(true)
        && line
            .session_id
            .as_deref()
            .is_none_or(|sid| sid == expected_sid)
}

pub(crate) fn is_non_bg_title(line: &LineFields) -> bool {
    line.kind.as_deref() == Some("custom-title")
        && line
            .custom_title
            .as_deref()
            .is_some_and(|t| !t.is_empty() && t != BG_COMPACT_TITLE)
}

pub(crate) fn parse_distinct_uuid(raw: &str, self_id: Uuid) -> Option<Uuid> {
    (raw.len() == 36)
        .then(|| Uuid::parse_str(raw).ok())?
        .filter(|id| !id.is_nil() && *id != self_id)
}
