//! Input parsing and validation for `work_impact_preview` (CL-726).

use super::paths::{ProposedPath, normalize_proposed_path};
use checklist_domain::identity::identifier_valid;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const DEFAULT_LIMIT: usize = 15;
pub(crate) const MAX_LIMIT: usize = 50;
const MAX_PATHS: usize = 100;
const MAX_KEYWORDS: usize = 30;
const MAX_EXPECTED_REVISIONS: usize = 100;

pub(crate) struct ImpactQuery {
    pub(crate) paths: Vec<ProposedPath>,
    pub(crate) task_id: Option<String>,
    pub(crate) triage_id: Option<String>,
    pub(crate) keywords: Vec<String>,
    pub(crate) expected_task_revisions: BTreeMap<String, i64>,
    pub(crate) include_completed: bool,
    pub(crate) limit: usize,
}

pub(crate) fn parse_query(args: &Value) -> Result<ImpactQuery, ReadError> {
    Ok(ImpactQuery {
        paths: parse_paths(args.get("paths"))?,
        task_id: opt_ident(args.get("task_id"), "task_id")?,
        triage_id: opt_ident(args.get("triage_id"), "triage_id")?,
        keywords: parse_keywords(args.get("keywords"))?,
        expected_task_revisions: parse_expected_revisions(args.get("expected_task_revisions"))?,
        include_completed: parse_bool(args.get("include_completed"), "include_completed", true)?,
        limit: parse_limit(args.get("limit"))?,
    })
}

fn parse_paths(val: Option<&Value>) -> Result<Vec<ProposedPath>, ReadError> {
    let arr = val.and_then(Value::as_array).ok_or_else(|| {
        invalid(
            "paths",
            "non-empty array of 1 to 100 file or directory paths",
        )
    })?;
    if arr.is_empty() || arr.len() > MAX_PATHS {
        return Err(invalid("paths", "between 1 and 100 paths"));
    }
    let (mut seen, mut out) = (BTreeSet::new(), Vec::with_capacity(arr.len()));
    for item in arr {
        let raw = item
            .as_str()
            .ok_or_else(|| invalid("paths", "array of path strings"))?;
        let norm = normalize_proposed_path(raw)?;
        if seen.insert(norm.canonical.clone()) {
            out.push(norm);
        }
    }
    Ok(out)
}

fn parse_keywords(val: Option<&Value>) -> Result<Vec<String>, ReadError> {
    let Some(v) = val.filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let arr = v
        .as_array()
        .ok_or_else(|| invalid("keywords", "array of strings"))?;
    if arr.len() > MAX_KEYWORDS {
        return Err(invalid("keywords", "at most 30 keywords"));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| invalid("keywords", "array of strings"))?;
        if s.len() > 200 || s.contains('\0') || s.chars().any(char::is_control) {
            return Err(invalid("keywords", "strings up to 200 bytes"));
        }
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_owned());
        }
    }
    Ok(out)
}

fn parse_expected_revisions(val: Option<&Value>) -> Result<BTreeMap<String, i64>, ReadError> {
    let Some(v) = val.filter(|v| !v.is_null()) else {
        return Ok(BTreeMap::new());
    };
    let obj = v.as_object().ok_or_else(|| {
        invalid(
            "expected_task_revisions",
            "object mapping task_id to revision",
        )
    })?;
    if obj.len() > MAX_EXPECTED_REVISIONS {
        return Err(invalid("expected_task_revisions", "at most 100 entries"));
    }
    let mut out = BTreeMap::new();
    for (task_id, rev_val) in obj {
        if !identifier_valid(task_id) {
            return Err(invalid("expected_task_revisions", "valid task IDs or keys"));
        }
        let rev = rev_val
            .as_i64()
            .filter(|&n| n >= 1)
            .ok_or_else(|| invalid("expected_task_revisions", "positive integer revisions"))?;
        out.insert(task_id.clone(), rev);
    }
    Ok(out)
}

fn opt_ident(val: Option<&Value>, field: &str) -> Result<Option<String>, ReadError> {
    let Some(v) = val.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let s = v
        .as_str()
        .filter(|s| identifier_valid(s))
        .ok_or_else(|| invalid(field, "valid identifier"))?;
    Ok(Some(s.to_owned()))
}

fn parse_bool(val: Option<&Value>, field: &str, default: bool) -> Result<bool, ReadError> {
    match val {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v.as_bool().ok_or_else(|| invalid(field, "boolean")),
    }
}

fn parse_limit(val: Option<&Value>) -> Result<usize, ReadError> {
    match val {
        None | Some(Value::Null) => Ok(DEFAULT_LIMIT),
        Some(v) => match v.as_i64() {
            Some(n) if (1..=MAX_LIMIT as i64).contains(&n) => Ok(n as usize),
            _ => Err(invalid("limit", "integer between 1 and 50")),
        },
    }
}

fn invalid(field: &str, expected: &str) -> ReadError {
    ReadError::Rule(
        "INVALID_INPUT",
        json!({"field": field, "expected": expected}),
    )
}
