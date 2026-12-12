//! Select the held Antigravity conversation whose log matches the MCP request.

use crate::{Refusal, file_tail::read_tail_until, gemini_paths::transcript_timestamp};
use serde_json::Value;
use std::{
    fs::File,
    io, thread,
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;

const RECENT: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_millis(50);
const FINAL_SCAN_RESERVE: Duration = Duration::from_millis(100);

/// Disambiguate verified held conversation IDs using contained transcript opens.
pub fn select(
    open: impl Fn(Uuid) -> io::Result<File>,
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
    let arguments = args_or_empty(&params["arguments"], &empty);
    let deadline = (!budget.is_zero()).then(|| Instant::now() + budget);
    let reserve = FINAL_SCAN_RESERVE.min(budget / 2);
    let exact = |call: &Value| call_matches(call, name, arguments, &empty);
    loop {
        let matches = scan_held(held, &open, &exact, deadline)?;
        let now = SystemTime::now();
        if let Some(id) = pending_match(&matches, now)? {
            check_deadline(deadline)?;
            return Ok(id);
        }
        let Some(end) = deadline else {
            return unique_recent(&matches, now).ok_or(Refusal::AmbiguousSession);
        };
        let remaining = end.saturating_duration_since(Instant::now());
        // Keep the final scan inside the caller's deadline before falling back.
        if remaining <= reserve {
            let chosen = unique_recent(&matches, now).ok_or(Refusal::AmbiguousSession)?;
            check_deadline(deadline)?;
            return Ok(chosen);
        }
        thread::sleep((remaining - reserve).min(POLL));
    }
}

fn scan_held(
    held: &[Uuid],
    open: &impl Fn(Uuid) -> io::Result<File>,
    exact: &impl Fn(&Value) -> bool,
    deadline: Option<Instant>,
) -> Result<Vec<(Uuid, TranscriptMatch)>, Refusal> {
    let mut matches = Vec::new();
    for &id in held {
        check_deadline(deadline)?;
        let Ok(file) = open(id) else {
            continue;
        };
        if let Some(matched) = transcript_match(file, exact, deadline)? {
            matches.push((id, matched));
        }
    }
    check_deadline(deadline)?;
    Ok(matches)
}

fn check_deadline(deadline: Option<Instant>) -> Result<(), Refusal> {
    if deadline.is_some_and(|end| Instant::now() >= end) {
        return Err(Refusal::AmbiguousSession);
    }
    Ok(())
}

fn pending_match(
    matches: &[(Uuid, TranscriptMatch)],
    now: SystemTime,
) -> Result<Option<Uuid>, Refusal> {
    let mut pending = matches
        .iter()
        .filter(|(_, found)| found.in_flight && found.recent(now));
    match (pending.next(), pending.next()) {
        (Some((id, _)), None) => Ok(Some(*id)),
        (Some(_), Some(_)) => Err(Refusal::AmbiguousSession),
        _ => Ok(None),
    }
}

struct TranscriptMatch {
    in_flight: bool,
    planner_time: SystemTime,
    mtime: SystemTime,
}

impl TranscriptMatch {
    fn recent(&self, now: SystemTime) -> bool {
        [self.mtime, self.planner_time]
            .into_iter()
            .all(|time| now.duration_since(time).is_ok_and(|age| age <= RECENT))
    }
}

fn unique_recent(matches: &[(Uuid, TranscriptMatch)], now: SystemTime) -> Option<Uuid> {
    let mut recent = matches.iter().filter(|(_, found)| found.recent(now));
    match (recent.next(), recent.next()) {
        (Some((id, _)), None) => Some(*id),
        _ => None,
    }
}

fn transcript_match(
    mut file: File,
    matches: impl Fn(&Value) -> bool,
    deadline: Option<Instant>,
) -> Result<Option<TranscriptMatch>, Refusal> {
    check_deadline(deadline)?;
    let Ok(mtime) = file.metadata().and_then(|meta| meta.modified()) else {
        return Ok(None);
    };
    let tail = match read_tail_until(&mut file, deadline) {
        Ok(tail) => tail,
        Err(Refusal::AmbiguousSession) => return Err(Refusal::AmbiguousSession),
        Err(_) => return Ok(None),
    };
    let Some((following, planner)) = latest_planner(&tail, deadline)? else {
        return Ok(None);
    };
    let Some(calls) = planner["tool_calls"].as_array() else {
        return Ok(None);
    };
    let Some(planner_time) = planner_time(&planner) else {
        return Ok(None);
    };
    Ok(calls.iter().any(matches).then_some(TranscriptMatch {
        in_flight: following == 0,
        planner_time,
        mtime,
    }))
}

fn latest_planner(
    tail: &[u8],
    deadline: Option<Instant>,
) -> Result<Option<(usize, Value)>, Refusal> {
    latest_planner_with(tail, || check_deadline(deadline))
}

fn latest_planner_with(
    tail: &[u8],
    mut check: impl FnMut() -> Result<(), Refusal>,
) -> Result<Option<(usize, Value)>, Refusal> {
    let mut following = 0usize;
    for line in tail.rsplit(|byte| *byte == b'\n') {
        check()?;
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if value["type"] == "PLANNER_RESPONSE" {
            return Ok(Some((following, value)));
        }
        following += 1;
    }
    Ok(None)
}

fn planner_time(record: &Value) -> Option<SystemTime> {
    let field = record
        .get("created_at")
        .or_else(|| record.get("timestamp"))?;
    transcript_timestamp(field.as_str()?)
}

fn call_matches(call: &Value, name: &str, arguments: &Value, empty: &Value) -> bool {
    let args = &call["args"];
    if call["name"] != "call_mcp_tool" {
        return call["name"] == name && args_or_empty(args, empty) == arguments;
    }
    let server = unquote(&args["ServerName"]);
    let tool = unquote(&args["ToolName"]);
    let Some(parsed) = args["Arguments"].as_str().map_or_else(
        || args["Arguments"].is_null().then_some(Value::Null),
        |text| serde_json::from_str(text).ok(),
    ) else {
        return false;
    };
    server.is_some_and(|server| server == "checklist" || server.starts_with("checklist_"))
        && tool.as_deref() == Some(name)
        && args_or_empty(&parsed, empty) == arguments
}

fn unquote(value: &Value) -> Option<String> {
    serde_json::from_str(value.as_str()?).ok()
}

fn args_or_empty<'a>(args: &'a Value, empty: &'a Value) -> &'a Value {
    if args.is_null() { empty } else { args }
}

#[cfg(test)]
mod tests;
