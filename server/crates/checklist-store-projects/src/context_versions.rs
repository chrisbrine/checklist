//! Scoped versions of a ticket's project context (CL-640, CL-719).

#[cfg(test)]
mod tests;

use crate::Fault;
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_core::cursors::{open_page, seal_stable_page};
use serde_json::{Map, Value, json};

pub const BLOCKS: [(&str, &str); 3] = [
    ("brief", "brief"),
    ("pins", "pinned_decisions"),
    ("policy", "policy"),
];

const WINDOW_SECONDS: i64 = 3600;
const MAX_VERSION_LENGTH: usize = 200;

pub struct VersionScope<'a> {
    pub binding: &'a Value,
    pub key: &'a [u8],
    pub now: i64,
}

pub struct TicketScope<'a> {
    pub project: &'a str,
    pub kind: &'a str,
    pub tags: &'a [Value],
}

pub fn validate_known(known: Option<&Value>) -> Result<(), Fault> {
    known_versions(known).map(|_| ())
}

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
            .and_then(|k| k.get(name))
            .and_then(Value::as_str)
            .is_some_and(|v| open_page(v, &basis, scope.now, scope.key).is_ok());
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
    let mut tags: Vec<&Value> = ticket.tags.iter().collect();
    tags.sort_by(|a, b| {
        a.as_str()
            .cmp(&b.as_str())
            .then_with(|| a.to_string().cmp(&b.to_string()))
    });
    tags.dedup();
    let scoped = json!([
        "checklist:project-context-version:v1",
        block,
        scope.binding,
        ticket.project,
        ticket.kind,
        tags,
        content
    ]);
    Ok(Digest::canonical(&scoped)
        .map_err(|_| Error::Conflict)?
        .to_string())
}
