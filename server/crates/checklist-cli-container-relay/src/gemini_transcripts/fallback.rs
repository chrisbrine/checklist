//! Bounded `transcript_full.jsonl` fallback when compact `transcript.jsonl` truncates call arguments.

use super::{
    CallTarget, TranscriptFile, call_matches, check_deadline, decode_name, is_checklist_server,
    latest_planner, planner_time,
};
use crate::{Refusal, file_tail::read_tail_until};
use serde_json::Value;
use std::{
    fs::File,
    io,
    time::{Instant, SystemTime},
};
use uuid::Uuid;

pub(super) const TAIL_LIMIT: u64 = 4 * 1024 * 1024;

pub(super) struct CompactPlanner {
    pub(super) value: Value,
    pub(super) time: SystemTime,
    pub(super) line_index: Option<usize>,
}

pub(super) fn needs_full_fallback(planner: &Value, calls: &[Value], name: &str) -> bool {
    let record_truncated = truncated_marks_calls(planner);
    calls.iter().any(|call| {
        (record_truncated || truncated_marks_args(call)) && call_targets_tool(call, name)
    })
}

pub(super) fn full_fallback_match(
    id: Uuid,
    open: &impl Fn(Uuid, TranscriptFile) -> io::Result<File>,
    compact: &CompactPlanner,
    target: &CallTarget<'_>,
    deadline: Option<Instant>,
) -> Result<Option<SystemTime>, Refusal> {
    check_deadline(deadline)?;
    let Ok(mut full) = open(id, TranscriptFile::Full) else {
        return Ok(None);
    };
    let Ok(meta) = full.metadata() else {
        return Ok(None);
    };
    let Ok(full_mtime) = meta.modified() else {
        return Ok(None);
    };
    let tail = match read_tail_until(&mut full, deadline) {
        Ok(tail) => tail,
        Err(Refusal::AmbiguousSession) => return Err(Refusal::AmbiguousSession),
        Err(_) => return Ok(None),
    };
    let complete = meta.len() < TAIL_LIMIT && (tail.len() as u64) < TAIL_LIMIT;
    let Some(record) = find_matching_planner(&tail, complete, compact, deadline)? else {
        return Ok(None);
    };
    let Some(calls) = record["tool_calls"].as_array() else {
        return Ok(None);
    };
    Ok(calls
        .iter()
        .any(|call| call_matches(call, target, true))
        .then_some(full_mtime))
}

fn find_matching_planner(
    tail: &[u8],
    complete: bool,
    compact: &CompactPlanner,
    deadline: Option<Instant>,
) -> Result<Option<Value>, Refusal> {
    if complete && let Some(index) = compact.line_index {
        check_deadline(deadline)?;
        let exact = tail
            .split(|byte| *byte == b'\n')
            .nth(index)
            .and_then(|line| serde_json::from_slice::<Value>(line).ok())
            .filter(|record| matches_compact_planner(record, compact));
        if exact.is_some() || compact.value.get("step_index").is_none() {
            return Ok(exact);
        }
    }
    if let Some(want_step) = compact.value.get("step_index").and_then(Value::as_i64) {
        return scan_by_step_index(tail, want_step, compact, deadline);
    }
    let Some((_, _, record)) = latest_planner(tail, deadline)? else {
        return Ok(None);
    };
    Ok(matches_compact_planner(&record, compact).then_some(record))
}

fn scan_by_step_index(
    tail: &[u8],
    want_step: i64,
    compact: &CompactPlanner,
    deadline: Option<Instant>,
) -> Result<Option<Value>, Refusal> {
    for line in tail.rsplit(|byte| *byte == b'\n') {
        check_deadline(deadline)?;
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let Some(step) = record.get("step_index").and_then(Value::as_i64) else {
            continue;
        };
        if step == want_step {
            return Ok(matches_compact_planner(&record, compact).then_some(record));
        }
        if step < want_step {
            return Ok(None);
        }
    }
    Ok(None)
}

fn matches_compact_planner(full: &Value, compact: &CompactPlanner) -> bool {
    if full["type"] != "PLANNER_RESPONSE" || planner_time(full) != Some(compact.time) {
        return false;
    }
    if compact.value.get("step_index").is_some()
        && full.get("step_index") != compact.value.get("step_index")
    {
        return false;
    }
    let (Some(compact_calls), Some(full_calls)) = (
        compact.value["tool_calls"].as_array(),
        full["tool_calls"].as_array(),
    ) else {
        return false;
    };
    compact_calls.len() == full_calls.len()
        && compact_calls
            .iter()
            .zip(full_calls.iter())
            .all(|(compact_call, full_call)| same_call_identity(compact_call, full_call))
}

fn same_call_identity(compact_call: &Value, full_call: &Value) -> bool {
    if compact_call["name"] != full_call["name"] {
        return false;
    }
    if compact_call["name"] != "call_mcp_tool" {
        return true;
    }
    decode_name(&compact_call["args"]["ServerName"], false)
        == decode_name(&full_call["args"]["ServerName"], true)
        && decode_name(&compact_call["args"]["ToolName"], false)
            == decode_name(&full_call["args"]["ToolName"], true)
}

fn truncated_marks_calls(record: &Value) -> bool {
    has_truncated_entry(&record["truncated_fields"], |field| {
        matches!(field, "tool_calls" | "Arguments" | "args")
            || field.starts_with("tool_calls.")
            || field.starts_with("tool_calls[")
            || field.ends_with(".Arguments")
            || field.ends_with(".args")
    })
}

fn truncated_marks_args(call: &Value) -> bool {
    let matches_arg = |field: &str| {
        matches!(field, "Arguments" | "args" | "args.Arguments") || field.ends_with(".Arguments")
    };
    has_truncated_entry(&call["truncated_fields"], matches_arg)
        || has_truncated_entry(&call["args"]["truncated_fields"], matches_arg)
}

fn has_truncated_entry(value: &Value, predicate: impl Fn(&str) -> bool) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().filter_map(Value::as_str).any(predicate))
}

fn call_targets_tool(call: &Value, name: &str) -> bool {
    if call["name"] != "call_mcp_tool" {
        return call["name"] == name;
    }
    let args = &call["args"];
    let server = decode_name(&args["ServerName"], false);
    let tool = decode_name(&args["ToolName"], false);
    server.is_some_and(|server| is_checklist_server(&server)) && tool.as_deref() == Some(name)
}
