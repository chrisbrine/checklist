//! Bounded streaming inspection of child Claude compaction transcripts (CL-839).

use serde::Deserialize;
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
};
use uuid::Uuid;

pub(crate) const BG_COMPACT_TITLE: &str = "T3 Code (background compaction)";
pub(crate) const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
const TAIL_SAMPLE_COUNT: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EventStamp {
    pub(crate) uuid: String,
    pub(crate) kind: Option<String>,
}

pub(crate) struct ChildCompaction {
    pub(crate) parent_id: Uuid,
    pub(crate) first_fork: EventStamp,
    pub(crate) last_fork: EventStamp,
    pub(crate) tail_forks: Vec<EventStamp>,
    pub(crate) cwd: Option<String>,
    pub(crate) entrypoint: Option<String>,
    pub(crate) restored_title: Option<String>,
    pub(crate) prefix_end: u64,
    pub(crate) boundary_offset: u64,
    pub(crate) boundary_len: usize,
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

/// Stream `child_id.jsonl` through its background-compaction switchover and verify
/// every structural invariant before any new turn.
pub(crate) fn inspect_child(
    file: &mut File,
    child_id: Uuid,
) -> io::Result<Option<ChildCompaction>> {
    file.seek(SeekFrom::Start(0))?;
    let (mut reader, mut buf, mut offset) = (BufReader::new(file), Vec::new(), 0u64);
    let mut state = ChildScan::new(child_id);
    while let Some(n) = read_bounded_line(&mut reader, &mut buf)? {
        let line_off = offset;
        offset += n as u64;
        let Some(parsed) = parse_nonblank(&buf) else {
            continue;
        };
        let Some(line) = parsed else {
            return Ok(None);
        };
        match state.visit(line, line_off, n) {
            Visit::Continue => {}
            Visit::Stop => {
                state.prefix_end = offset;
                break;
            }
            Visit::Reject => return Ok(None),
        }
    }
    if state.prefix_end == 0 {
        state.prefix_end = offset;
    }
    Ok(state.finish())
}

enum Visit {
    Continue,
    Stop,
    Reject,
}

#[derive(Default)]
struct ChildScan {
    child_id: Uuid,
    expected_sid: String,
    parent_id: Option<Uuid>,
    first_fork: Option<EventStamp>,
    last_fork: Option<EventStamp>,
    tail_forks: Vec<EventStamp>,
    last_copied_uuid: Option<String>,
    cwd: Option<String>,
    entrypoint: Option<String>,
    seen_bg_title: bool,
    seen_compact_enqueue: bool,
    boundary_uuid: Option<String>,
    boundary_offset: u64,
    boundary_len: usize,
    seen_summary: bool,
    restored_title: Option<String>,
    has_post_compact_turn: bool,
    prefix_end: u64,
}

impl ChildScan {
    fn new(child_id: Uuid) -> Self {
        Self {
            child_id,
            expected_sid: child_id.to_string(),
            ..Self::default()
        }
    }

    fn visit(&mut self, line: LineFields, offset: u64, len: usize) -> Visit {
        if !line_identity_ok(&line, &self.expected_sid) {
            return Visit::Reject;
        }
        if self.cwd.is_none() {
            self.cwd = line.cwd.clone();
        }
        if self.entrypoint.is_none() {
            self.entrypoint = line.entrypoint.clone();
        }
        if let Some(ff) = line.forked_from {
            return self.visit_forked(ff, line.uuid, line.kind);
        }
        if self.boundary_uuid.is_none() {
            self.visit_pre_boundary(&line, offset, len)
        } else {
            self.visit_post_boundary(&line)
        }
    }

    fn visit_forked(
        &mut self,
        ff: ForkedFrom,
        local_uuid: Option<String>,
        kind: Option<String>,
    ) -> Visit {
        let Some(parent) = parse_distinct_uuid(&ff.session_id, self.child_id) else {
            return Visit::Reject;
        };
        if ff.message_uuid.is_empty() || self.parent_id.is_some_and(|prior| prior != parent) {
            return Visit::Reject;
        }
        self.parent_id = Some(parent);
        if self.boundary_uuid.is_none() && local_uuid.is_some() {
            self.last_copied_uuid = local_uuid;
        }
        let stamp = EventStamp {
            uuid: ff.message_uuid,
            kind,
        };
        self.first_fork.get_or_insert_with(|| stamp.clone());
        self.last_fork = Some(stamp.clone());
        self.tail_forks.push(stamp);
        if self.tail_forks.len() > TAIL_SAMPLE_COUNT {
            self.tail_forks.remove(0);
        }
        Visit::Continue
    }

    fn visit_pre_boundary(&mut self, line: &LineFields, offset: u64, len: usize) -> Visit {
        match line.kind.as_deref() {
            Some("custom-title") if line.custom_title.as_deref() == Some(BG_COMPACT_TITLE) => {
                self.seen_bg_title = true;
            }
            Some("queue-operation")
                if line.operation.as_deref() == Some("enqueue")
                    && line.content.as_deref() == Some("/compact") =>
            {
                self.seen_compact_enqueue = true;
            }
            Some("system") if line.subtype.as_deref() == Some("compact_boundary") => {
                return self.record_boundary(line, offset, len);
            }
            Some("user" | "assistant") => return Visit::Reject,
            _ => {}
        }
        Visit::Continue
    }

    fn record_boundary(&mut self, line: &LineFields, offset: u64, len: usize) -> Visit {
        let manual = line
            .compact_metadata
            .as_ref()
            .and_then(|m| m.trigger.as_deref())
            == Some("manual");
        let valid_parent =
            line.logical_parent_uuid.is_some() && line.logical_parent_uuid == self.last_copied_uuid;
        let Some(uuid) = line.uuid.clone().filter(|id| !id.is_empty()) else {
            return Visit::Reject;
        };
        if !manual || !valid_parent || !self.seen_bg_title || !self.seen_compact_enqueue {
            return Visit::Reject;
        }
        self.boundary_uuid = Some(uuid);
        self.boundary_offset = offset;
        self.boundary_len = len;
        Visit::Continue
    }

    fn visit_post_boundary(&mut self, line: &LineFields) -> Visit {
        if line.is_compact_summary == Some(true)
            && line.kind.as_deref() == Some("user")
            && line.parent_uuid == self.boundary_uuid
        {
            self.seen_summary = true;
        } else if is_non_bg_title(line) {
            self.restored_title = line.custom_title.clone();
        } else if is_real_post_compact_turn(line) {
            self.has_post_compact_turn = true;
            return Visit::Stop;
        }
        Visit::Continue
    }

    fn finish(self) -> Option<ChildCompaction> {
        let switched = self.restored_title.is_some() || self.has_post_compact_turn;
        if !self.seen_summary || !switched || self.boundary_uuid.is_none() {
            return None;
        }
        Some(ChildCompaction {
            parent_id: self.parent_id?,
            first_fork: self.first_fork?,
            last_fork: self.last_fork?,
            tail_forks: self.tail_forks,
            cwd: self.cwd,
            entrypoint: self.entrypoint,
            restored_title: self.restored_title,
            prefix_end: self.prefix_end,
            boundary_offset: self.boundary_offset,
            boundary_len: self.boundary_len,
        })
    }
}

pub(crate) fn parse_nonblank(buf: &[u8]) -> Option<Option<LineFields>> {
    (!buf.iter().all(u8::is_ascii_whitespace))
        .then(|| serde_json::from_slice::<LineFields>(buf).ok())
}

pub(crate) fn read_bounded_line(
    reader: &mut BufReader<&mut File>,
    buf: &mut Vec<u8>,
) -> io::Result<Option<usize>> {
    buf.clear();
    let n = reader
        .take((MAX_LINE_BYTES + 1) as u64)
        .read_until(b'\n', buf)?;
    Ok((n > 0 && n <= MAX_LINE_BYTES).then_some(n))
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

fn is_real_post_compact_turn(line: &LineFields) -> bool {
    match line.kind.as_deref() {
        Some("assistant") => true,
        Some("user") if line.is_compact_summary != Some(true) && line.is_meta != Some(true) => {
            !matches!(
                line.message.as_ref().and_then(|m| m.content.as_ref()),
                Some(MsgContent::Text(t))
                    if t.starts_with("<command-") || t.starts_with("<local-command-")
            )
        }
        _ => false,
    }
}

pub(crate) fn parse_distinct_uuid(raw: &str, self_id: Uuid) -> Option<Uuid> {
    (raw.len() == 36)
        .then(|| Uuid::parse_str(raw).ok())?
        .filter(|id| !id.is_nil() && *id != self_id)
}
