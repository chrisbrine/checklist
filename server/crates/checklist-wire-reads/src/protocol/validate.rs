//! Shared portable bounds and format checks for browser/owner-web projection decoders.

use super::{MAX_PROJECTS, MAX_ROWS, PAGE_BYTES, cursor_valid, id_valid};
use crate::json_input;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T> {
    data: T,
}

pub fn scope_projects_valid(allowed: &[String], project_id: &Option<String>) -> bool {
    bounded_unique(allowed.iter().map(String::as_str), MAX_PROJECTS)
        && optional_id(project_id)
        && (allowed.is_empty()
            || project_id
                .as_ref()
                .is_none_or(|p| allowed.contains(p)))
}

pub fn scope_includes(allowed: &[String], project_id: &Option<String>, project: &str) -> bool {
    id_valid(project)
        && match project_id {
            Some(selected) => selected == project,
            None => allowed.iter().any(|id| id == project),
        }
}

pub fn decode_envelope<T, S>(
    body: &str,
    selected: &str,
    cap: usize,
    invalid: &'static str,
    scope_ok: impl FnOnce(&S) -> bool,
    validate: impl FnOnce(&T, &S) -> bool,
) -> Result<String, &'static str>
where
    T: DeserializeOwned + Serialize,
    S: DeserializeOwned,
{
    if body.len() > cap || selected.len() > PAGE_BYTES {
        return Err(invalid);
    }
    let scope: S = json_input::decode(selected.as_bytes()).map_err(|_| invalid)?;
    let envelope: Envelope<T> = json_input::decode(body.as_bytes()).map_err(|_| invalid)?;
    if !scope_ok(&scope) || !validate(&envelope.data, &scope) {
        return Err(invalid);
    }
    serde_json::to_string(&envelope.data).map_err(|_| invalid)
}

pub fn pagination_valid(rows: usize, more: bool, next: &Option<String>) -> bool {
    rows <= MAX_ROWS
        && match (more, next) {
            (true, Some(cursor)) => rows > 0 && cursor_valid(cursor),
            (false, None) => true,
            _ => false,
        }
}

pub fn decimal_u64(value: &str) -> Option<u64> {
    value.parse::<u64>().ok().filter(|n| value == n.to_string())
}

pub fn revision_valid(value: &str) -> bool {
    value
        .parse::<i64>()
        .is_ok_and(|n| n > 0 && value == n.to_string())
}

pub fn digest_valid(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn optional_id(id: &Option<String>) -> bool {
    id.as_deref().is_none_or(id_valid)
}

pub fn bounded_unique<'a>(ids: impl Iterator<Item = &'a str>, max: usize) -> bool {
    let mut seen = BTreeSet::new();
    ids.take(max + 1)
        .all(|id| seen.len() < max && id_valid(id) && seen.insert(id))
}

pub fn unique_items<T: Ord>(items: impl Iterator<Item = T>, max: usize) -> bool {
    let mut seen = BTreeSet::new();
    items
        .take(max + 1)
        .all(|item| seen.len() < max && seen.insert(item))
}
