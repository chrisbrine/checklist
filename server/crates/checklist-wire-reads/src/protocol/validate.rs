//! Shared portable bounds and format checks for browser/owner-web projection decoders.

use super::{MAX_PROJECTS, MAX_ROWS, PAGE_BYTES, cursor_valid, id_valid};
use crate::json_input;
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{DeserializeOwned, Error, SeqAccess, Visitor},
};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashSet},
    fmt,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T> {
    data: T,
}

/// Validated, deduplicated set of up to `MAX_PROJECTS` project identifiers with O(1) lookup.
#[derive(Default)]
pub struct AllowedProjects(HashSet<String>);

impl AllowedProjects {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn contains(&self, project: &str) -> bool {
        self.0.contains(project)
    }
}

impl<'de> Deserialize<'de> for AllowedProjects {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_seq(AllowedProjectsVisitor)
    }
}

struct AllowedProjectsVisitor;

impl<'de> Visitor<'de> for AllowedProjectsVisitor {
    type Value = AllowedProjects;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a bounded unique sequence of project identifiers")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let cap = seq.size_hint().unwrap_or(0).min(MAX_PROJECTS);
        let mut set = HashSet::with_capacity(cap);
        while let Some(id) = seq.next_element::<String>()? {
            push_project::<A::Error>(&mut set, id)?;
        }
        Ok(AllowedProjects(set))
    }
}

fn push_project<E: Error>(set: &mut HashSet<String>, id: String) -> Result<(), E> {
    if set.len() >= MAX_PROJECTS || !id_valid(&id) || !set.insert(id) {
        return Err(E::custom("invalid allowed_projects"));
    }
    Ok(())
}

thread_local! {
    static STORED_PROJECTS: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

/// Replace the thread-local allowed project set used when a scope sets `use_stored_projects: true`.
pub fn set_stored_projects(ids_json: &str) -> Result<(), &'static str> {
    if ids_json.len() > PAGE_BYTES {
        return Err("Invalid allowed project list");
    }
    let allowed: AllowedProjects =
        json_input::decode(ids_json.as_bytes()).map_err(|_| "Invalid allowed project list")?;
    STORED_PROJECTS.with(|slot| *slot.borrow_mut() = allowed.0);
    Ok(())
}

/// Clear the thread-local allowed project set (called on session wipe).
pub fn clear_stored_projects() {
    STORED_PROJECTS.with(|slot| slot.borrow_mut().clear());
}

pub fn scope_projects_valid(
    allowed: &AllowedProjects,
    use_stored: bool,
    project_id: &Option<String>,
) -> bool {
    if use_stored && !allowed.is_empty() {
        return false;
    }
    if !optional_id(project_id) {
        return false;
    }
    if use_stored {
        return STORED_PROJECTS.with(|slot| {
            let set = slot.borrow();
            set.is_empty() || project_id.as_deref().is_none_or(|p| set.contains(p))
        });
    }
    allowed.is_empty() || project_id.as_deref().is_none_or(|p| allowed.contains(p))
}

pub fn scope_includes(
    allowed: &AllowedProjects,
    use_stored: bool,
    project_id: &Option<String>,
    project: &str,
) -> bool {
    id_valid(project)
        && match project_id {
            Some(selected) => selected == project,
            None if use_stored => STORED_PROJECTS.with(|slot| slot.borrow().contains(project)),
            None => allowed.contains(project),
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
    if selected.len() > PAGE_BYTES {
        return Err(invalid);
    }
    let scope: S = json_input::decode(selected.as_bytes()).map_err(|_| invalid)?;
    if !scope_ok(&scope) {
        return Err(invalid);
    }
    decode_envelope_with_scope(body, &scope, cap, invalid, validate)
}

pub fn decode_envelope_with_scope<T, S>(
    body: &str,
    scope: &S,
    cap: usize,
    invalid: &'static str,
    validate: impl FnOnce(&T, &S) -> bool,
) -> Result<String, &'static str>
where
    T: DeserializeOwned + Serialize,
{
    if body.len() > cap {
        return Err(invalid);
    }
    let envelope: Envelope<T> = json_input::decode(body.as_bytes()).map_err(|_| invalid)?;
    if !validate(&envelope.data, scope) {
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

fn canonical_unsigned_digits(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && (bytes.len() == 1 || bytes[0] != b'0')
        && bytes.iter().all(u8::is_ascii_digit)
}

pub fn decimal_u64(value: &str) -> Option<u64> {
    canonical_unsigned_digits(value)
        .then(|| value.parse::<u64>().ok())
        .flatten()
}

pub fn revision_valid(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes[0] != b'0'
        && bytes.iter().all(u8::is_ascii_digit)
        && value.parse::<i64>().is_ok_and(|n| n > 0)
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
