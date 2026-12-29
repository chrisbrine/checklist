//! Validated `task_create` readiness, atomic links, and field helpers (CL-641).

use super::super::{validate_kind, validate_priority};
use checklist_store_core::Error;
pub(super) use checklist_store_core::ticket_batch::CreateLink;
use checklist_store_core::ticket_batch::parse_create_links;
use checklist_store_events::EventDraft;
use checklist_store_projects::{Actor, Fault, id, new_id, string};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};

macro_rules! binds { ($q:expr, $($v:expr),+ $(,)?) => { $q$(.bind($v))+ }; }

pub(super) struct CreateInput<'a> {
    pub title: &'a str,
    pub brief: &'a str,
    pub readiness: &'a str,
    pub kind: &'a str,
    pub priority: &'a str,
    pub links: Vec<CreateLink<'a>>,
}

pub(super) fn parse_create_input(args: &Value) -> Result<CreateInput<'_>, Fault> {
    let title = string(&args["title"], 2000, false)?;
    let brief = args
        .get("brief")
        .map(|v| string(v, 65536, true))
        .transpose()?
        .unwrap_or_default();
    let readiness = validated_readiness(args, brief)?;
    let (kind, priority) = (
        args["kind"].as_str().unwrap_or("work"),
        args["priority"].as_str().unwrap_or("normal"),
    );
    validate_kind(kind)?;
    validate_priority(priority)?;
    let links = parse_create_links(args, |v| id(v).ok())
        .map_err(|(code, details)| Fault::Rule(code, details))?;
    Ok(CreateInput {
        title,
        brief,
        readiness,
        kind,
        priority,
        links,
    })
}

fn validated_readiness<'a>(args: &'a Value, brief: &str) -> Result<&'a str, Fault> {
    let r = match args.get("readiness").filter(|v| !v.is_null()) {
        None => "draft",
        Some(v) => v
            .as_str()
            .filter(|s| matches!(*s, "draft" | "ready"))
            .ok_or_else(|| {
                Fault::Rule(
                    "INVALID_INPUT",
                    json!({"field": "readiness", "expected": ["draft", "ready"]}),
                )
            })?,
    };
    if r == "ready" && brief.trim().is_empty() {
        let d = json!({"field": "brief", "expected": "non-empty brief when readiness is ready"});
        return Err(Fault::Rule("NOT_READY", d));
    }
    Ok(r)
}

pub(super) async fn insert_links(
    db: &mut PgConnection,
    p: &str,
    source: &str,
    links: &[CreateLink<'_>],
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<Vec<Value>, Fault> {
    if links.is_empty() {
        return Ok(Vec::new());
    }
    let uniq: Vec<&str> = HashSet::<&str>::from_iter(links.iter().map(|l| l.target))
        .into_iter()
        .collect();
    let sql = "SELECT id::text FROM checklist.tickets WHERE project_id=$1 AND id=ANY($2::text[]) AND NOT purged";
    if binds!(sqlx::query_scalar::<_, String>(sql), p, &uniq)
        .fetch_all(&mut *db)
        .await?
        .len()
        != uniq.len()
    {
        return Err(Fault::Rule("NOT_FOUND", json!({"field": "links"})));
    }
    let (mut ids, mut targets, mut rels, mut reqs) = (vec![], vec![], vec![], vec![]);
    for l in links {
        ids.push(new_id());
        targets.push(l.target);
        rels.push(l.relation);
        reqs.push(l.required);
    }
    let q = sqlx::query_scalar::<_, Value>(include_str!("insert_links.sql"));
    let edges = binds!(q, p, source, &ids, &targets, &rels, &reqs)
        .fetch_all(&mut *db)
        .await?;
    let mut by_id = HashMap::with_capacity(edges.len());
    for e in edges {
        if let Some(eid) = e["id"].as_str() {
            by_id.insert(eid.to_owned(), e);
        }
    }
    let mut created = Vec::with_capacity(links.len());
    for (l, rid) in links.iter().zip(ids) {
        let edge = by_id.remove(&rid).ok_or(Error::Conflict)?;
        let pl = json!({"relation": l.relation, "target_task_id": l.target, "relation_id": rid});
        events.push(actor.event(p, (source, "task"), "relation_added", 1, pl));
        created.push(edge);
    }
    Ok(created)
}
