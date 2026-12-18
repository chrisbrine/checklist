mod links;

use super::{assignment, assignment_provenance, get, replace_tags, starter_fields, status_for};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_projects::{Actor, CommandResult, Fault, epics, id, new_id};
use links::{insert_links, parse_create_input};
use serde_json::{Value, json};
use sqlx::PgConnection;

struct EpicInfo<'a> {
    id: &'a str,
    key: String,
    name: String,
    revision: i64,
}

pub(super) async fn create(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> CommandResult {
    let input = parse_create_input(args)?;
    let status = status_for(db, p, "queued").await?;
    let mut epic = required_epic(db, p, args).await?;
    let (key, number) = next_key(db, p, args).await?;
    let task = new_id();
    let tags = super::validate_tags(db, p, args.get("tag_ids")).await?;
    let (owner, assignee) = assignment(db, p, input.kind, args.get("planned_assignee")).await?;
    let details = details(db, p, args, actor, input.kind, &tags).await?;
    sqlx::query("INSERT INTO checklist.tickets
        (project_id,id,key,revision,epic_id,status_id,title,brief,kind,readiness,priority,assigned_owner,assigned_session_id,details,created_at,updated_at)
        VALUES ($1,$2,$3,1,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,statement_timestamp(),statement_timestamp())")
        .bind(p).bind(&task).bind(&key).bind(epic.id).bind(status["id"].as_str()).bind(input.title).bind(input.brief)
        .bind(input.kind).bind(input.readiness).bind(input.priority).bind(owner).bind(assignee).bind(details).execute(&mut *db).await?;
    replace_tags(db, p, &task, &tags).await?;
    let created_links = insert_links(db, p, &task, &input.links, actor, events).await?;
    sqlx::query("UPDATE checklist.projects SET next_ticket_number=$2 WHERE id=$1")
        .bind(p)
        .bind(number)
        .execute(&mut *db)
        .await?;
    epic.revision = epics::record_membership(db, p, epic.id).await?;
    events.push(actor.event(p, (&task, "task"), "task_created", 1, json!({"key":key})));
    format_created_ticket(db, p, &task, &epic, created_links).await
}

async fn format_created_ticket(
    db: &mut PgConnection,
    p: &str,
    task: &str,
    epic: &EpicInfo<'_>,
    created_links: Vec<Value>,
) -> CommandResult {
    let mut data = get(db, p, task).await?;
    let key = data["key"].as_str().ok_or(Error::Conflict)?;
    data["triage_membership"] = json!({"state":"none","text":format!("{key} is in no Triage.")});
    data["epic_membership"] = json!({
        "epic_id": epic.id, "epic_key": epic.key, "epic_name": epic.name, "revision": epic.revision
    });
    data["links"] = Value::Array(created_links);
    Ok(data)
}

async fn details(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    actor: &Actor,
    kind: &str,
    tags: &[String],
) -> CommandResult {
    let acceptance = match args.get("acceptance") {
        Some(value) => checklist_domain::acceptance::normalize_items(value).map_err(
            |(field, expected)| {
                Fault::Rule(
                    "INVALID_INPUT",
                    json!({"field": field, "expected": expected}),
                )
            },
        )?,
        None => Vec::new(),
    };
    let mut details = json!({"created_by":actor.principal,"origin":actor.origin(),"tag_ids":tags,
        "acceptance_revision":1,"acceptance":acceptance});
    let provenance = assignment_provenance(
        db,
        p,
        args.get("planned_assignee"),
        args.get("assignment_reason"),
        actor,
    )
    .await?;
    if let Some((reason, value)) = provenance {
        details["assignment_reason"] = json!(reason);
        details["assignment_provenance"] = value;
    }
    if let Some(value) = args.get("planned_assignee") {
        details["planned_assignee"] = value.clone();
    }
    if let Some(reference) = args
        .get("owner_request_ref")
        .filter(|value| value.is_object())
    {
        details["owner_request_ref"] = reference.clone();
    }
    if let Some(fields) = starter_fields(args.get("starter_fields"), kind)? {
        details["starter_fields"] = fields;
    }
    Ok(details)
}

async fn required_epic<'a>(
    db: &mut PgConnection,
    p: &str,
    args: &'a Value,
) -> Result<EpicInfo<'a>, Fault> {
    let epic = match id(&args["epic_id"]) {
        Ok(epic) => epic,
        Err(_) => {
            let epics: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('id',id,'key',key,'name',name)
                FROM checklist.epics WHERE project_id=$1 AND NOT archived ORDER BY storage_order LIMIT 200")
                .bind(p).fetch_all(&mut *db).await?;
            return Err(Fault::Rule("EPIC_REQUIRED", json!({"epics":epics})));
        }
    };
    let (archived, revision, key, name): (bool, i64, String, String) = sqlx::query_as(
        "SELECT archived,revision::bigint,key,name FROM checklist.epics WHERE project_id=$1 AND id=$2",
    )
    .bind(p)
    .bind(epic)
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(|| Fault::Rule("NOT_FOUND", json!({"field": "epic_id"})))?;
    if archived {
        return Err(Fault::Rule(
            "INVALID_INPUT",
            json!({"field":"epic_id","expected":"non-archived epic"}),
        ));
    }
    if let Some(expected) = args
        .get("expected_epic_revision")
        .filter(|value| !value.is_null())
    {
        let expected = expected.as_i64().filter(|&n| n >= 0).ok_or_else(|| {
            Fault::Rule(
                "INVALID_INPUT",
                json!({"field": "expected_epic_revision", "expected": "nonnegative integer"}),
            )
        })?;
        if expected != revision {
            return Err(Fault::Rule(
                "REVISION_CONFLICT",
                json!({"field": "expected_epic_revision", "epic_id": epic, "current_revision": revision}),
            ));
        }
    }

    Ok(EpicInfo {
        id: epic,
        key,
        name,
        revision,
    })
}
async fn next_key(db: &mut PgConnection, p: &str, args: &Value) -> Result<(String, i64), Fault> {
    let (prefix, mut number): (String, i64) =
        sqlx::query_as("SELECT key_prefix,next_ticket_number FROM checklist.projects WHERE id=$1")
            .bind(p)
            .fetch_one(&mut *db)
            .await?;
    let explicit = args.get("key").map(explicit_key).transpose()?;
    loop {
        let key = explicit.map_or_else(|| format!("{prefix}-{number}"), str::to_owned);
        number = number.checked_add(1).ok_or(Error::Conflict)?;
        if !key_exists(db, p, &key).await? {
            return Ok((key, number));
        }
        if explicit.is_some() {
            return Err(Fault::code("KEY_CONFLICT"));
        }
    }
}

/// A created key must be readable by task_get, so both use one validator.
fn explicit_key(value: &Value) -> Result<&str, Fault> {
    value
        .as_str()
        .filter(|key| crate::ticket_ref_valid(key) && !key.trim().is_empty())
        .ok_or_else(|| {
            Fault::Rule(
                "INVALID_INPUT",
                json!({"field":"key","expected":"1 to 512 UTF-8 bytes without control characters"}),
            )
        })
}

async fn key_exists(db: &mut PgConnection, p: &str, key: &str) -> Result<bool, Fault> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.tickets WHERE project_id=$1 AND key=$2)",
    )
    .bind(p)
    .bind(key)
    .fetch_one(db)
    .await?)
}
