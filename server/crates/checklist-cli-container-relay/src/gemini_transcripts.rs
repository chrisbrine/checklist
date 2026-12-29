//! Select the held Antigravity conversation whose log matches the MCP request.

mod fallback;
mod poll;

use crate::{
    Refusal,
    file_tail::{covers_whole_file, read_tail_until},
    gemini_paths::transcript_timestamp,
};
use fallback::{CompactPlanner, full_fallback_match, needs_full_fallback};
use poll::{FileStamp, PollState, scan_held};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::File,
    io, thread,
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;

const RECENT: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_millis(50);
const FINAL_SCAN_RESERVE: Duration = Duration::from_millis(100);

/// Which Antigravity transcript file to open under `.system_generated/logs/`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TranscriptFile {
    Compact,
    Full,
}

impl TranscriptFile {
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::Compact => "transcript.jsonl",
            Self::Full => "transcript_full.jsonl",
        }
    }
}

pub(super) struct CallTarget<'a> {
    pub(super) name: &'a str,
    pub(super) arguments: &'a Value,
    pub(super) empty: &'a Value,
}

/// Disambiguate verified held conversation IDs using contained transcript opens.
pub fn select(
    open: impl Fn(Uuid, TranscriptFile) -> io::Result<File>,
    held: &[Uuid],
    request: &Value,
    budget: Duration,
) -> Result<Uuid, Refusal> {
    match held {
        [] => return Err(Refusal::NoSessionId),
        [only] => return Ok(*only),
        _ => {}
    }
    let params = &request["params"];
    let name = params["name"].as_str().ok_or(Refusal::AmbiguousSession)?;
    let empty = Value::Object(Default::default());
    let target = CallTarget {
        name,
        arguments: args_or_empty(&params["arguments"], &empty),
        empty: &empty,
    };
    let deadline = (!budget.is_zero()).then(|| Instant::now() + budget);
    let reserve = FINAL_SCAN_RESERVE.min(budget / 2);
    let mut cache: BTreeMap<Uuid, PollState> = BTreeMap::new();
    loop {
        let matches = scan_held(held, &open, &target, deadline, &mut cache)?;
        let now = SystemTime::now();
        if let Some(id) = pending_match(&matches, now)? {
            check_deadline(deadline)?;
            return Ok(id);
        }
        let Some(end) = deadline else {
            return unique_recent(&matches, now).ok_or(Refusal::AmbiguousSession);
        };
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining <= reserve {
            let chosen = unique_recent(&matches, now).ok_or(Refusal::AmbiguousSession)?;
            check_deadline(deadline)?;
            return Ok(chosen);
        }
        thread::sleep((remaining - reserve).min(POLL));
    }
}

pub(super) fn check_deadline(deadline: Option<Instant>) -> Result<(), Refusal> {
    deadline
        .is_none_or(|end| Instant::now() < end)
        .then_some(())
        .ok_or(Refusal::AmbiguousSession)
}

fn pending_match(
    matches: &[(Uuid, TranscriptMatch)],
    now: SystemTime,
) -> Result<Option<Uuid>, Refusal> {
    let mut pending = matches.iter().filter(|(_, m)| m.in_flight && m.recent(now));
    match (pending.next(), pending.next()) {
        (Some((id, _)), None) => Ok(Some(*id)),
        (Some(_), Some(_)) => Err(Refusal::AmbiguousSession),
        _ => Ok(None),
    }
}

#[derive(Clone)]
pub(super) struct TranscriptMatch {
    in_flight: bool,
    planner_time: SystemTime,
    mtime: SystemTime,
    full_mtime: Option<SystemTime>,
}
impl TranscriptMatch {
    fn recent(&self, now: SystemTime) -> bool {
        [Some(self.mtime), Some(self.planner_time), self.full_mtime]
            .into_iter()
            .flatten()
            .all(|t| now.duration_since(t).is_ok_and(|age| age <= RECENT))
    }
}

fn unique_recent(matches: &[(Uuid, TranscriptMatch)], now: SystemTime) -> Option<Uuid> {
    let mut recent = matches.iter().filter(|(_, m)| m.recent(now));
    match (recent.next(), recent.next()) {
        (Some((id, _)), None) => Some(*id),
        _ => None,
    }
}

struct CompactRead {
    line_index: usize,
    following: usize,
    planner: Value,
    planner_time: SystemTime,
    mtime: SystemTime,
    complete: bool,
}

fn read_compact_planner(
    file: &mut File,
    stamp: FileStamp,
    deadline: Option<Instant>,
) -> Result<Option<CompactRead>, Refusal> {
    check_deadline(deadline)?;
    let tail = match read_tail_until(file, deadline) {
        Ok(tail) => tail,
        Err(Refusal::AmbiguousSession) => return Err(Refusal::AmbiguousSession),
        Err(_) => return Ok(None),
    };
    let Some((line_index, following, planner)) = latest_planner(&tail, deadline)? else {
        return Ok(None);
    };
    let Some(planner_time) = planner_time(&planner) else {
        return Ok(None);
    };
    let complete = covers_whole_file(stamp.len, &tail);
    Ok(Some(CompactRead {
        line_index,
        following,
        planner,
        planner_time,
        mtime: stamp.mtime,
        complete,
    }))
}

fn transcript_match(
    id: Uuid,
    compact_file: &mut File,
    compact_stamp: FileStamp,
    open: &impl Fn(Uuid, TranscriptFile) -> io::Result<File>,
    target: &CallTarget<'_>,
    deadline: Option<Instant>,
) -> Result<(Option<TranscriptMatch>, bool, Option<FileStamp>), Refusal> {
    let Some(read) = read_compact_planner(compact_file, compact_stamp, deadline)? else {
        return Ok((None, false, None));
    };
    let Some(calls) = read.planner["tool_calls"].as_array() else {
        return Ok((None, false, None));
    };
    let make = |full_mtime| TranscriptMatch {
        in_flight: read.following == 0,
        planner_time: read.planner_time,
        mtime: read.mtime,
        full_mtime,
    };
    if calls.iter().any(|call| call_matches(call, target, false)) {
        return Ok((Some(make(None)), false, None));
    }
    if !needs_full_fallback(&read.planner, calls, target.name) {
        return Ok((None, false, None));
    }
    let full_stamp = open(id, TranscriptFile::Full)
        .ok()
        .and_then(|f| FileStamp::of(&f));
    let compact = CompactPlanner {
        value: read.planner,
        time: read.planner_time,
        line_index: read.complete.then_some(read.line_index),
    };
    let matched = full_fallback_match(id, open, &compact, target, deadline)?.map(|m| make(Some(m)));
    Ok((matched, true, full_stamp))
}

pub(super) fn latest_planner(
    tail: &[u8],
    deadline: Option<Instant>,
) -> Result<Option<(usize, usize, Value)>, Refusal> {
    latest_planner_with(tail, || check_deadline(deadline))
}

fn latest_planner_with(
    tail: &[u8],
    mut check: impl FnMut() -> Result<(), Refusal>,
) -> Result<Option<(usize, usize, Value)>, Refusal> {
    let (mut following, mut end) = (0usize, tail.len());
    for line in tail.rsplit(|&b| b == b'\n') {
        check()?;
        let start = end - line.len();
        end = start.saturating_sub(1);
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if value["type"] == "PLANNER_RESPONSE" {
            let line_index = tail[..start].iter().filter(|&&b| b == b'\n').count();
            return Ok(Some((line_index, following, value)));
        }
        following += 1;
    }
    Ok(None)
}

pub(super) fn planner_time(record: &Value) -> Option<SystemTime> {
    let field = record
        .get("created_at")
        .or_else(|| record.get("timestamp"))?;
    transcript_timestamp(field.as_str()?)
}

pub(super) fn call_matches(call: &Value, target: &CallTarget<'_>, full: bool) -> bool {
    let args = &call["args"];
    if call["name"] != "call_mcp_tool" {
        return call["name"] == target.name
            && args_or_empty(args, target.empty) == target.arguments;
    }
    let (server, tool) = (
        decode_name(&args["ServerName"], full),
        decode_name(&args["ToolName"], full),
    );
    let Some(parsed) = decode_arguments(&args["Arguments"], full) else {
        return false;
    };
    server.is_some_and(|s| is_checklist_server(&s))
        && tool.as_deref() == Some(target.name)
        && args_or_empty(&parsed, target.empty) == target.arguments
}

pub(super) fn is_checklist_server(server: &str) -> bool {
    server == "checklist" || server.starts_with("checklist_")
}

pub(super) fn decode_name(value: &Value, full: bool) -> Option<String> {
    let text = value.as_str()?;
    serde_json::from_str::<String>(text)
        .ok()
        .or_else(|| full.then(|| text.to_owned()))
}

fn decode_arguments(value: &Value, full: bool) -> Option<Value> {
    if let Some(text) = value.as_str() {
        serde_json::from_str(text).ok()
    } else if value.is_null() {
        Some(Value::Null)
    } else {
        (full && value.is_object()).then(|| value.clone())
    }
}

fn args_or_empty<'a>(args: &'a Value, empty: &'a Value) -> &'a Value {
    if args.is_null() { empty } else { args }
}

#[cfg(test)]
mod tests;
