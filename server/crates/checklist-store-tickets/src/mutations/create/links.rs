//! Validated `task_create` readiness, atomic links, and field helpers (CL-641).

use super::super::{raw, validate_kind, validate_priority};
use crate::sql_edge;
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_projects::{Actor, Fault, id, new_id, string};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashSet;

const MAX_CREATE_LINKS: usize = 50;

pub(super) struct CreateInput<'a> {
    pub title: &'a str,
    pub brief: &'a str,
    pub readiness: &'a str,
    pub kind: &'a str,
    pub priority: &'a str,
    pub links: Vec<CreateLink<'a>>,
}

pub(super) struct CreateLink<'a> {
    pub target: &'a str,
    pub relation: &'a str,
    pub required: bool,
}

pub(super) fn parse_create_input(args: &Value) -> Result<CreateInput<'_>, Fault> {
    let title = string(&args["title"], 2000, false)?;
    let brief = args
        .get("brief")
        .map(|v| string(v, 65536, true))
        .transpose()?
        .unwrap_or_default();
    let readiness = validated_readiness(args, brief)?;
    let kind = args["kind"].as_str().unwrap_or("work");
    validate_kind(kind)?;
    let priority = args["priority"].as_str().unwrap_or("normal");
    validate_priority(priority)?;
    let links = parse_links(args)?;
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
    let readiness = match args.get("readiness").filter(|v| !v.is_null()) {
        None => "draft",
        Some(value) => value
            .as_str()
            .filter(|s| matches!(*s, "draft" | "ready"))
            .ok_or_else(|| {
                Fault::Rule(
                    "INVALID_INPUT",
                    json!({"field": "readiness", "expected": ["draft", "ready"]}),
                )
            })?,
    };
    if readiness == "ready" && brief.trim().is_empty() {
        return Err(Fault::Rule(
            "NOT_READY",
            json!({"field": "brief", "expected": "non-empty brief when readiness is ready"}),
        ));
    }
    Ok(readiness)
}

fn parse_links(args: &Value) -> Result<Vec<CreateLink<'_>>, Fault> {
    let Some(raw_links) = args.get("links").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let items = raw_links
        .as_array()
        .filter(|list| list.len() <= MAX_CREATE_LINKS)
        .ok_or_else(|| {
            Fault::Rule(
                "INVALID_INPUT",
                json!({"field": "links", "limit": MAX_CREATE_LINKS, "expected": "array of at most 50 link objects"}),
            )
        })?;
    let mut seen = HashSet::with_capacity(items.len());
    let mut parsed = Vec::with_capacity(items.len());
    for item in items {
        let link = parse_link_item(item)?;
        if !seen.insert((link.target, link.relation)) {
            return Err(Fault::Rule(
                "RELATION_EXISTS",
                json!({"field": "links", "target_task_id": link.target, "relation": link.relation}),
            ));
        }
        parsed.push(link);
    }
    Ok(parsed)
}

fn parse_link_item(item: &Value) -> Result<CreateLink<'_>, Fault> {
    let obj = item.as_object().ok_or_else(|| {
        Fault::Rule(
            "INVALID_INPUT",
            json!({"field": "links", "expected": "object with target_task_id, optional relation and required"}),
        )
    })?;
    if obj
        .keys()
        .any(|key| !matches!(key.as_str(), "target_task_id" | "relation" | "required"))
    {
        return Err(Fault::Rule(
            "INVALID_INPUT",
            json!({"field": "links", "expected": "only target_task_id, relation and required"}),
        ));
    }
    let target = obj
        .get("target_task_id")
        .and_then(|v| id(v).ok())
        .ok_or_else(|| {
            Fault::Rule(
                "INVALID_INPUT",
                json!({"field": "links", "expected": "valid target_task_id"}),
            )
        })?;
    let relation = match obj.get("relation").filter(|v| !v.is_null()) {
        None => "depends_on",
        Some(v) => v
            .as_str()
            .filter(|r| matches!(*r, "depends_on" | "related_to" | "parent_child"))
            .ok_or_else(|| {
                Fault::Rule(
                    "INVALID_INPUT",
                    json!({"field": "links", "expected": ["depends_on", "related_to", "parent_child"]}),
                )
            })?,
    };
    let required = match obj.get("required").filter(|v| !v.is_null()) {
        None => relation == "depends_on",
        Some(v) => v.as_bool().ok_or_else(|| {
            Fault::Rule(
                "INVALID_INPUT",
                json!({"field": "links", "expected": "boolean required"}),
            )
        })?,
    };
    Ok(CreateLink {
        target,
        relation,
        required,
    })
}

pub(super) async fn insert_links(
    db: &mut PgConnection,
    p: &str,
    source: &str,
    links: &[CreateLink<'_>],
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<Vec<Value>, Fault> {
    let mut created = Vec::with_capacity(links.len());
    for link in links {
        let target_row = raw(db, p, link.target).await.map_err(|err| match err {
            Error::NotFound => Fault::Rule("NOT_FOUND", json!({"field": "links"})),
            other => Fault::from(other),
        })?;
        if target_row["purged"] == true {
            return Err(Fault::Rule("NOT_FOUND", json!({"field": "links"})));
        }
        let relation_id = new_id();
        let edge: Value = sqlx::query_scalar(concat!(
            "INSERT INTO checklist.relations AS r
                (project_id,id,revision,source_task_id,target_task_id,relation,required,state,created_at)
                VALUES($1,$2,1,$3,$4,$5,$6,'active',statement_timestamp()) RETURNING ",
            sql_edge!()
        ))
        .bind(p)
        .bind(&relation_id)
        .bind(source)
        .bind(link.target)
        .bind(link.relation)
        .bind(link.required)
        .fetch_one(&mut *db)
        .await?;
        events.push(actor.event(
            p,
            (source, "task"),
            "relation_added",
            1,
            json!({
                "relation": link.relation,
                "target_task_id": link.target,
                "relation_id": relation_id
            }),
        ));
        created.push(edge);
    }
    Ok(created)
}
