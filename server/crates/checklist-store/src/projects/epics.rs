use super::{Actor, CommandResult, Fault, ReadState, id, new_id, revision, string};
use crate::{
    Error,
    events::{EPIC_DELETED, EventDraft},
};
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::time::Instant;

macro_rules! sql_epic { () => { "SELECT details || jsonb_strip_nulls(jsonb_build_object('id',id,'project_id',project_id,
    'key',key,'revision',revision,'name',name,'archived',archived,'kind','epic','created_at',created_at,'updated_at',updated_at))
    FROM checklist.epics" }; }

pub(crate) async fn get(db: &mut PgConnection, p: &str, id: &str) -> Result<Value, Error> {
    sqlx::query_scalar(concat!(sql_epic!(), " WHERE project_id=$1 AND id=$2"))
        .bind(p)
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)
}

async fn projection(db: &mut PgConnection, p: &str, mut epic: Value) -> Result<Value, Error> {
    let id = epic["id"].as_str().ok_or(Error::Conflict)?;
    let members: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('task_id',id,
        'joined_at',COALESCE(details->>'epic_joined_at',created_at::text)) FROM checklist.tickets
        WHERE project_id=$1 AND epic_id=$2 AND NOT purged ORDER BY storage_order LIMIT 10001",
    )
    .bind(p)
    .bind(id)
    .fetch_all(db)
    .await?;
    if members.len() > 10000 {
        return Err(Error::Conflict);
    }
    epic["task_ids"] = json!(members.iter().map(|v| &v["task_id"]).collect::<Vec<_>>());
    epic["members"] = json!(members);
    Ok(epic)
}

pub(super) async fn list(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    state: &ReadState<'_>,
) -> CommandResult {
    let key = args
        .get("key")
        .map(|v| string(v, 4000, false))
        .transpose()?;
    let epic_id = args.get("epic_id").map(id).transpose()?;
    let limit = args["limit"].as_i64().unwrap_or(200);
    if !(1..=200).contains(&limit)
        || (key.is_some() || epic_id.is_some()) && args.get("cursor").is_some()
        || key.is_some() && epic_id.is_some()
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    if let Some(epic_id) = epic_id {
        let groups = match get(db, p, epic_id).await {
            Ok(epic) => vec![projection(db, p, epic).await?],
            Err(Error::NotFound) => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        return Ok(json!({"groups":groups}));
    }
    let binding = Digest::canonical(&(&state.binding, "epic_list", p, limit))?.to_string();
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let after = match args["cursor"].as_str() {
        Some(cursor) => crate::tickets::open_page(cursor, &binding, now, state.key)?,
        None => 0,
    };
    let rows: Vec<(i64, Value)> = sqlx::query_as(
        "SELECT storage_order, details || jsonb_strip_nulls(jsonb_build_object('id',id,'project_id',project_id,
            'key',key,'revision',revision,'name',name,'archived',archived,'kind','epic',
            'created_at',created_at,'updated_at',updated_at))
         FROM checklist.epics WHERE project_id=$1 AND storage_order>$3
            AND ($2::text IS NULL OR upper(key)=upper($2))
         ORDER BY storage_order LIMIT $4",
    )
    .bind(p).bind(key).bind(after).bind(if key.is_some() { 201 } else { limit+1 })
    .fetch_all(&mut *db).await?;
    if key.is_some() && rows.len() > 1 {
        let matches: Vec<_> = rows
            .iter()
            .map(|(_, row)| {
                json!({
                    "id":row["id"],"key":row["key"],"title":row["name"],
                })
            })
            .collect();
        return Err(Fault::Rule("AMBIGUOUS_GROUP", json!({"matches":matches})));
    }
    let mut next = None;
    if rows.len() > limit as usize {
        let (last, _) = &rows[limit as usize - 1];
        next = Some(crate::tickets::seal_page(*last, &binding, now, state.key)?);
    }
    let mut groups = Vec::new();
    for (_, row) in rows.into_iter().take(limit as usize) {
        groups.push(projection(db, p, row).await?);
    }
    let mut data = json!({"groups":groups});
    if let Some(cursor) = next {
        data["next_cursor"] = json!(cursor);
    }
    Ok(data)
}

pub(crate) async fn record_membership(
    db: &mut PgConnection,
    p: &str,
    epic: &str,
) -> Result<i64, Error> {
    sqlx::query_scalar("UPDATE checklist.epics SET details=details || '{\"has_held_ticket\":true}',
        revision=revision+1,updated_at=statement_timestamp() WHERE project_id=$1 AND id=$2 RETURNING revision::bigint")
        .bind(p).bind(epic).fetch_optional(db).await?.ok_or(Error::NotFound)
}

pub(crate) async fn write(
    db: &mut PgConnection,
    p: &str,
    method: &str,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> CommandResult {
    if method == "group_membership" {
        membership(db, p, args, actor, events).await?;
        let epic = id(args.get("group_id").unwrap_or(&args["epic_id"]))?;
        let row = get(db, p, epic).await?;
        return Ok(projection(db, p, row).await?);
    }
    let eid;
    if method == "epic_create" {
        eid = new_id();
        let name = string(&args["name"], 200, false)?;
        let brief = brief(args)?.unwrap_or_default();
        let (prefix, mut number): (String, i64) = sqlx::query_as(
            "SELECT key_prefix,next_epic_number FROM checklist.projects WHERE id=$1",
        )
        .bind(p)
        .fetch_one(&mut *db)
        .await?;
        let key = loop {
            let key = format!("{prefix}-E{number}");
            let occupied: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM checklist.epics WHERE project_id=$1 AND key=$2)",
            )
            .bind(p)
            .bind(&key)
            .fetch_one(&mut *db)
            .await?;
            number = number.checked_add(1).ok_or(Error::Conflict)?;
            if !occupied {
                break key;
            }
        };
        sqlx::query("UPDATE checklist.projects SET next_epic_number=$2 WHERE id=$1")
            .bind(p)
            .bind(number)
            .execute(&mut *db)
            .await?;
        sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name,created_at,updated_at,details)
            VALUES($1,$2,$3,1,$4,statement_timestamp(),statement_timestamp(),$5)")
            .bind(p).bind(&eid).bind(key).bind(name).bind(json!({"brief":brief,"description":brief})).execute(&mut *db).await?;
        events.push(actor.event(p, &eid, "epic", "epic_created", 1, json!({})));
    } else {
        eid = id(args.get("group_id").unwrap_or(&args["epic_id"]))?.to_owned();
        let old = get(db, p, &eid).await?;
        let rev = old["revision"].as_i64().ok_or(Error::Conflict)?;
        revision(args, rev)?;
        let name = args
            .get("name")
            .map(|v| string(v, 200, false))
            .transpose()?
            .or(old["name"].as_str());
        let archived = args["archived"]
            .as_bool()
            .unwrap_or(old["archived"] == true);
        if archived
            && sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM checklist.tickets
            WHERE project_id=$1 AND epic_id=$2 AND NOT archived AND NOT trashed AND NOT purged)",
            )
            .bind(p)
            .bind(&eid)
            .fetch_one(&mut *db)
            .await?
        {
            return Err(Fault::code("EPIC_IN_USE"));
        }
        let patch = brief(args)?.map_or_else(
            || json!({}),
            |brief| json!({"brief":brief,"description":brief}),
        );
        sqlx::query(
            "UPDATE checklist.epics SET name=$3,archived=$4,details=details || $5,
            revision=revision+1,updated_at=statement_timestamp() WHERE project_id=$1 AND id=$2",
        )
        .bind(p)
        .bind(&eid)
        .bind(name)
        .bind(archived)
        .bind(patch)
        .execute(&mut *db)
        .await?;
        events.push(actor.event(p, &eid, "epic", "group_edited", rev + 1, json!({})));
    }
    let row = get(db, p, &eid).await?;
    Ok(projection(db, p, row).await?)
}

fn brief(args: &Value) -> Result<Option<&str>, Fault> {
    args.get("brief")
        .or_else(|| args.get("description"))
        .or_else(|| args.get("purpose"))
        .map(|v| string(v, 65536, true))
        .transpose()
}

pub(crate) async fn membership(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<i64, Fault> {
    let epic = id(args.get("group_id").unwrap_or(&args["epic_id"]))?;
    let task = id(&args["task_id"])?;
    let target = get(db, p, epic).await?;
    revision(args, target["revision"].as_i64().ok_or(Error::Conflict)?)?;
    let (source, mut task_revision): (Option<String>,i64) = sqlx::query_as(
        "SELECT epic_id::text,revision::bigint FROM checklist.tickets WHERE project_id=$1 AND id=$2 AND NOT purged")
        .bind(p).bind(task).fetch_optional(&mut *db).await?.ok_or(Error::NotFound)?;
    if let Some(expected) = args.get("expected_task_revision") {
        revision(&json!({"expected_revision":expected}), task_revision)?;
    }
    let action = args["action"].as_str().unwrap_or("add");
    match action {
        "remove" if source.as_deref() == Some(epic) => return Err(Fault::code("EPIC_REQUIRED")),
        "remove" => (),
        "add" | "move" => {
            if source.as_deref() != Some(epic) {
                if target["archived"] == true {
                    return Err(Fault::code("INVALID_INPUT"));
                }
                if let Some(source) = &source {
                    if action != "move"
                        || args.get("expected_task_revision").is_none()
                        || args["from_epic_id"] != source.as_str()
                    {
                        return Err(Fault::Rule(
                            "EPIC_MOVE_REQUIRED",
                            json!({"from_epic_id":source,"task_revision":task_revision}),
                        ));
                    }
                    let previous = get(db, p, source).await?;
                    revision(
                        &json!({"expected_revision":args["from_epic_revision"]}),
                        previous["revision"].as_i64().ok_or(Error::Conflict)?,
                    )?;
                    let rev = record_membership(db, p, source).await?;
                    events.push(actor.event(
                        p,
                        source,
                        "epic",
                        "epic_task_moved_out",
                        rev,
                        json!({"task_id":task,"to_epic_id":epic}),
                    ));
                }
                task_revision = sqlx::query_scalar("UPDATE checklist.tickets SET epic_id=$3,revision=revision+1,
                    updated_at=statement_timestamp(),details=details || jsonb_build_object('epic_joined_at',statement_timestamp())
                    WHERE project_id=$1 AND id=$2 RETURNING revision::bigint").bind(p).bind(task).bind(epic).fetch_one(&mut *db).await?;
            }
        }
        _ => return Err(Fault::code("INVALID_INPUT")),
    }
    let rev = record_membership(db, p, epic).await?;
    events.push(actor.event(
        p,
        epic,
        "epic",
        &format!("epic_member_{action}"),
        rev,
        json!({"task_id":task,"from_epic_id":source}),
    ));
    Ok(task_revision)
}

pub(super) async fn delete(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> CommandResult {
    let begin = Instant::now();
    // Each statement gets only the unspent part of the same proof budget.
    async fn deadline(db: &mut PgConnection, begin: Instant) -> Result<(), Fault> {
        let millis = 250_i128 - begin.elapsed().as_millis() as i128;
        if millis <= 0 {
            return Err(Fault::code("EPIC_HISTORY_UNPROVEN"));
        }
        sqlx::query("SELECT set_config('statement_timeout',$1,true)")
            .bind(format!("{millis}ms"))
            .execute(db)
            .await?;
        Ok(())
    }
    let eid = id(&args["epic_id"])?;
    let epic = get(db, p, eid).await?;
    let rev = epic["revision"].as_i64().ok_or(Error::Conflict)?;
    revision(args, rev)?;
    deadline(db, begin).await?;
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.tickets WHERE project_id=$1 AND epic_id=$2)",
    )
    .bind(p)
    .bind(eid)
    .fetch_one(&mut *db)
    .await?;
    if current
        || epic["task_ids"].as_array().is_some_and(|a| !a.is_empty())
        || epic["members"].as_array().is_some_and(|a| !a.is_empty())
    {
        return Err(Fault::code("EPIC_HAS_TICKETS"));
    }
    deadline(db, begin).await?;
    let history: Vec<(String, String)> = sqlx::query_as(
        "SELECT id::text,kind FROM checklist.events
        WHERE project_id=$1 AND entity_id=$2 ORDER BY seq LIMIT 10001",
    )
    .bind(p)
    .bind(eid)
    .fetch_all(&mut *db)
    .await?;
    if history.len() > 10000 {
        return Err(Fault::code("EPIC_HISTORY_UNPROVEN"));
    }
    if epic["has_held_ticket"] == true
        || history
            .iter()
            .any(|(_, kind)| kind.starts_with("epic_member_") || kind == "epic_task_moved_out")
    {
        return Err(Fault::code("EPIC_HELD_TICKETS"));
    }
    if history.len() as i64 != rev
        || history
            .iter()
            .filter(|(_, kind)| kind == "epic_created")
            .count()
            != 1
        || history
            .iter()
            .any(|(_, kind)| !matches!(kind.as_str(), "epic_created" | "group_edited"))
    {
        return Err(Fault::code("EPIC_HISTORY_UNPROVEN"));
    }
    let history_ids: Vec<_> = history.iter().map(|(id, _)| id.as_str()).collect();
    let mut targets = history_ids.clone();
    targets.push(eid);
    deadline(db, begin).await?;
    let (unproven, referenced): (bool,bool) = sqlx::query_as("SELECT
        EXISTS(SELECT 1 FROM checklist.epic_unproven_sources),
        EXISTS(SELECT 1 FROM checklist.epic_incoming_refs
            WHERE target=ANY($3::text[]) AND NOT (source_project_id IS NOT DISTINCT FROM $1::text AND
              ((source_kind='record' AND source_id=$2) OR (source_kind='event' AND source_id=ANY($4::text[])))))")
        .bind(p).bind(eid).bind(&targets).bind(&history_ids).fetch_one(&mut *db).await?;
    if unproven {
        return Err(Fault::code("EPIC_HISTORY_UNPROVEN"));
    }
    if referenced {
        return Err(Fault::code("EPIC_REFERENCED"));
    }
    deadline(db, begin).await?;
    sqlx::query("DELETE FROM checklist.events WHERE project_id=$1 AND entity_id=$2")
        .bind(p)
        .bind(eid)
        .execute(&mut *db)
        .await?;
    deadline(db, begin).await?;
    sqlx::query("DELETE FROM checklist.epics WHERE project_id=$1 AND id=$2")
        .bind(p)
        .bind(eid)
        .execute(&mut *db)
        .await?;
    deadline(db, begin).await?;
    sqlx::query("INSERT INTO checklist.retired_epic_targets(target) SELECT unnest($1::text[])")
        .bind(targets)
        .execute(&mut *db)
        .await?;
    deadline(db, begin).await?;
    sqlx::query("SET LOCAL statement_timeout=0")
        .execute(&mut *db)
        .await?;
    let display = actor.display(db, p).await?;
    let result = json!({"deleted":true,"epic_id":eid,"key":epic["key"],"name":epic["name"],
        "expected_revision":rev,"origin":actor.origin(),"actor":actor.principal,"actor_display":display});
    events.push(actor.event(p, p, "project", EPIC_DELETED, rev, result.clone()));
    Ok(result)
}
