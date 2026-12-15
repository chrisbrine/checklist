//! Scoped versions of a ticket's project context (CL-640). A worker's `task_context`
//! returns the project brief, the pinned decisions that apply to the ticket and the
//! effective policy for its kind, each with a sealed version in `context_versions`. A
//! caller that passes a current version back gets that block omitted and named in
//! `unchanged`. A version is bound to the caller's scope (store incarnation, credential and
//! grant generation), the project, the ticket's kind and tags and the block's content, and
//! it expires after a day. Versions only select reply content: no write accepts one, and
//! writes keep their direction cursor and revision guards.

#[cfg(test)]
mod tests;

use crate::Fault;
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_cursors::{open_page, seal_stable_page};
use serde_json::{Map, Value, json};

/// Each versioned block: its version name and the project context field it covers.
pub const BLOCKS: [(&str, &str); 3] = [
    ("brief", "brief"),
    ("pins", "pinned_decisions"),
    ("policy", "policy"),
];

/// A version stays the same string within this window; it opens for a day after it.
const WINDOW_SECONDS: i64 = 3600;

/// The longest version string a caller may pass back.
const MAX_VERSION_LENGTH: usize = 200;

/// The caller scope and sealing key of one read.
pub struct VersionScope<'a> {
    /// Store incarnation, credential and grant generation of the caller.
    pub binding: &'a Value,
    /// The store's 32-byte context version key.
    pub key: &'a [u8],
    /// The read time in seconds since the epoch.
    pub now: i64,
}

/// What a ticket's context applies to besides the caller.
pub struct TicketScope<'a> {
    pub project: &'a str,
    pub kind: &'a str,
    pub tags: &'a [Value],
}

/// Add `context_versions` to a ticket's project `context` and omit each block whose
/// current version is in `known`. With `known`, `unchanged` names the omitted fields.
pub fn apply(
    scope: &VersionScope<'_>,
    ticket: &TicketScope<'_>,
    context: &mut Value,
    known: Option<&Value>,
) -> Result<(), Fault> {
    let known = known_versions(known)?;
    let mut versions = Map::new();
    let mut unchanged = Vec::new();
    let bucket = scope.now - scope.now.rem_euclid(WINDOW_SECONDS);
    for (name, field) in BLOCKS {
        let basis = basis(scope, ticket, name, &context[field])?;
        let current = known
            .and_then(|known| known.get(name))
            .and_then(Value::as_str)
            .is_some_and(|version| open_page(version, &basis, scope.now, scope.key).is_ok());
        versions.insert(
            name.into(),
            json!(seal_stable_page(0, &basis, bucket, scope.key)?),
        );
        if current {
            context
                .as_object_mut()
                .ok_or(Error::Conflict)?
                .remove(field);
            unchanged.push(field);
        }
    }
    context["context_versions"] = Value::Object(versions);
    if known.is_some() {
        context["unchanged"] = json!(unchanged);
    }
    Ok(())
}

/// The caller's versions: absent, or an object of known block names and short strings.
fn known_versions(known: Option<&Value>) -> Result<Option<&Map<String, Value>>, Fault> {
    let refuse = || {
        Fault::Rule(
            "INVALID_INPUT",
            json!({"field":"context_versions","expected":"object of brief, pins and policy versions"}),
        )
    };
    let Some(known) = known.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let known = known.as_object().ok_or_else(refuse)?;
    let valid = known.iter().all(|(name, version)| {
        BLOCKS.iter().any(|(block, _)| block == name)
            && version
                .as_str()
                .is_some_and(|v| v.len() <= MAX_VERSION_LENGTH)
    });
    if !valid {
        return Err(refuse());
    }
    Ok(Some(known))
}

fn basis(
    scope: &VersionScope<'_>,
    ticket: &TicketScope<'_>,
    block: &str,
    content: &Value,
) -> Result<String, Fault> {
    let scoped = json!([
        "checklist:project-context-version:v1",
        block,
        scope.binding,
        ticket.project,
        ticket.kind,
        ticket.tags,
        content
    ]);
    let digest = Digest::canonical(&scoped).map_err(|_| Error::Conflict)?;
    Ok(digest.to_string())
}
