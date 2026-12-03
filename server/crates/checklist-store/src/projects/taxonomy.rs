use super::{Actor, CommandResult, Fault, id, new_id, revision, string};
use crate::{Error, events::EventDraft};
use checklist_domain::projects::{protected_category, status_category};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(crate) async fn rows(
    db: &mut PgConnection,
    ids: &[&str],
    family: &str,
) -> Result<Vec<Value>, Error> {
    let query = match family {
        "status" => {
            "SELECT to_jsonb(t)-'storage_order'-'updated_at' FROM checklist.statuses t
            WHERE project_id=ANY($1::text[]) ORDER BY storage_order LIMIT 10001"
        }
        "tag" => {
            "SELECT to_jsonb(t)-'storage_order' FROM checklist.tags t
            WHERE project_id=ANY($1::text[]) ORDER BY storage_order LIMIT 10001"
        }
        _ => return Err(Error::InvalidInput),
    };
    Ok(sqlx::query_scalar(query).bind(ids).fetch_all(db).await?)
}

pub(super) async fn read(db: &mut PgConnection, p: &str) -> Result<Value, Error> {
    let version: i64 =
        sqlx::query_scalar("SELECT taxonomy_revision::bigint FROM checklist.projects WHERE id=$1")
            .bind(p)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::NotFound)?;
    let statuses = rows(db, &[p], "status").await?;
    let tags = rows(db, &[p], "tag").await?;
    Ok(json!({"statuses":statuses,"tags":tags,"revision":version}))
}

pub(super) async fn read_version(
    db: &mut PgConnection,
    p: &str,
    version: Option<i64>,
) -> Result<Value, Error> {
    let current = read(db, p).await?;
    let Some(version) = version else {
        return Ok(current);
    };
    if current["revision"] == version {
        return Ok(current);
    }
    sqlx::query_scalar(
        "SELECT details || jsonb_build_object('created_at',created_at) FROM checklist.project_revisions
        WHERE project_id=$1 AND family='taxonomy_revision' AND version=$2",
    )
    .bind(p)
    .bind(version)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)
}

pub(super) async fn write(
    db: &mut PgConnection,
    p: &str,
    method: &str,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> CommandResult {
    let (family, action) = method.split_once('_').ok_or(Error::InvalidInput)?;
    let is_status = family == "status";
    let mut value = if action == "create" {
        json!({"id":new_id(),"project_id":p,"revision":1,"retired":false,"sort_order":0,"color":"gray"})
    } else {
        let id = id(&args[format!("{family}_id")])?;
        let sql = if is_status {
            "SELECT to_jsonb(t)-'storage_order'-'updated_at' FROM checklist.statuses t WHERE project_id=$1 AND id=$2"
        } else {
            "SELECT to_jsonb(t)-'storage_order' FROM checklist.tags t WHERE project_id=$1 AND id=$2"
        };
        let mut row: Value = sqlx::query_scalar(sql)
            .bind(p)
            .bind(id)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::NotFound)?;
        let version = row["revision"].as_i64().ok_or(Error::Conflict)?;
        revision(args, version)?;
        row["revision"] = json!(version + 1);
        row
    };
    let id = value["id"].as_str().ok_or(Error::Conflict)?.to_owned();
    let version = value["revision"].as_i64().ok_or(Error::Conflict)?;
    if action == "retire" {
        if is_status {
            retire_status(db, p, &id, &value, args, actor, events).await?;
        }
        value["retired"] = json!(true);
    } else {
        if args.get("name").is_some() || action == "create" {
            value["name"] = json!(string(&args["name"], 100, false)?);
        }
        if let Some(color) = args.get("color") {
            value["color"] = if color.is_null() {
                Value::Null
            } else {
                json!(string(color, 100, false)?)
            };
        }
        if let Some(order) = args.get("sort_order") {
            value["sort_order"] = json!(order.as_i64().ok_or(Error::InvalidInput)?);
        }
        if is_status {
            let prior = value["category"].as_str();
            let category = args["category"].as_str().or(prior).unwrap_or("parked");
            if !status_category(category) {
                return Err(Fault::code("INVALID_INPUT"));
            }
            if prior.is_some_and(|s| s != category) {
                return Err(Fault::code("POLICY_DENIED"));
            }
            value["category"] = json!(category);
        }
    }

    let retired = value["retired"] == true;
    let name = value["name"].as_str().ok_or(Error::Conflict)?;
    let order = value["sort_order"].as_i64().ok_or(Error::Conflict)?;
    let color = value["color"].as_str();
    if is_status {
        sqlx::query("INSERT INTO checklist.statuses(project_id,id,revision,name,category,color,sort_order,retired)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT (project_id,id) DO UPDATE SET
            revision=excluded.revision,name=excluded.name,color=excluded.color,sort_order=excluded.sort_order,
            retired=excluded.retired,updated_at=statement_timestamp()").bind(p).bind(&id).bind(version)
            .bind(name).bind(value["category"].as_str()).bind(color).bind(order).bind(retired).execute(&mut *db).await?;
    } else {
        sqlx::query("INSERT INTO checklist.tags(project_id,id,revision,name,color,sort_order,retired)
            VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT (project_id,id) DO UPDATE SET
            revision=excluded.revision,name=excluded.name,color=excluded.color,sort_order=excluded.sort_order,
            retired=excluded.retired").bind(p).bind(&id).bind(version).bind(name)
            .bind(color).bind(order).bind(retired).execute(&mut *db).await?;
    }
    let taxonomy: i64 = sqlx::query_scalar("UPDATE checklist.projects SET revision=revision+1,
        taxonomy_revision=taxonomy_revision+1,updated_at=statement_timestamp() WHERE id=$1 RETURNING taxonomy_revision::bigint")
        .bind(p).fetch_one(&mut *db).await?;
    let snapshot = read(db, p).await?;
    let snapshot = json!({"id":new_id(),"project_id":p,"taxonomy_revision":taxonomy,"statuses":snapshot["statuses"],"tags":snapshot["tags"],"revision":1});
    if serde_json::to_vec(&snapshot)
        .map_err(|_| Error::Conflict)?
        .len()
        > 220_000
    {
        return Err(Fault::code("RESULT_TOO_LARGE"));
    }
    sqlx::query("INSERT INTO checklist.project_revisions(project_id,id,family,revision,version,created_at,details)
        VALUES ($1,$2,'taxonomy_revision',1,$3,statement_timestamp(),$4)")
        .bind(p).bind(snapshot["id"].as_str()).bind(taxonomy).bind(snapshot).execute(&mut *db).await?;
    events.push(actor.event(
        p,
        &id,
        family,
        &format!("{family}_updated"),
        version,
        json!({"origin":actor.origin()}),
    ));
    Ok(value)
}

async fn retire_status(
    db: &mut PgConnection,
    p: &str,
    status: &str,
    value: &Value,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<(), Fault> {
    let category = value["category"].as_str().ok_or(Error::Conflict)?;
    if let Some(target) = args.get("remap_target_status_id") {
        let target = id(target)?;
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM checklist.statuses
            WHERE project_id=$1 AND id=$2 AND NOT retired AND category=$3)",
        )
        .bind(p)
        .bind(target)
        .bind(category)
        .fetch_one(&mut *db)
        .await?;
        if !valid || target == status {
            return Err(Fault::code("INVALID_TRANSITION"));
        }
        let expected = args["expected_task_revisions"].as_object();
        // Compare the exact selection separately so a stale revision or claim
        // cannot hide a membership conflict. The project fence covers both
        // reads and the update.
        let selected: (i64, i64) = sqlx::query_as(
            "SELECT count(*),count(*) FILTER (WHERE id=ANY($3::text[]))
             FROM checklist.tickets WHERE project_id=$1 AND status_id=$2",
        )
        .bind(p)
        .bind(status)
        .bind(
            expected
                .into_iter()
                .flat_map(|map| map.keys().map(String::as_str))
                .collect::<Vec<_>>(),
        )
        .fetch_one(&mut *db)
        .await?;
        if selected.0 != selected.1 || selected.0 != expected.map_or(0, |m| m.len()) as i64 {
            return Err(Fault::code("REVISION_CONFLICT"));
        }
        let mut after = 0_i64;
        loop {
            let affected: Vec<(String, i64, bool, i64)> = sqlx::query_as(
                "SELECT id::text,revision::bigint,
                 active_attempt_id IS NOT NULL OR details ? 'active_verification_request_id',
                 storage_order FROM checklist.tickets WHERE project_id=$1 AND status_id=$2
                 AND storage_order>$3 ORDER BY storage_order LIMIT 200",
            )
            .bind(p)
            .bind(status)
            .bind(after)
            .fetch_all(&mut *db)
            .await?;
            for (id, current, active, order) in &affected {
                revision(
                    &json!({"expected_revision":expected.and_then(|map| map.get(id))}),
                    *current,
                )?;
                if *active {
                    return Err(Fault::code("CLAIM_CONFLICT"));
                }
                events.push(actor.event(
                    p,
                    id,
                    "task",
                    "status_remapped",
                    current + 1,
                    json!({"from_status_id":status,"to_status_id":target}),
                ));
                after = *order;
            }
            if affected.is_empty() {
                break;
            }
            let ids: Vec<_> = affected.iter().map(|row| row.0.as_str()).collect();
            sqlx::query("UPDATE checklist.tickets SET status_id=$3,revision=revision+1,
                updated_at=statement_timestamp() WHERE project_id=$1 AND status_id=$2 AND id=ANY($4::text[])")
                .bind(p).bind(status).bind(target).bind(&ids).execute(&mut *db).await?;
            if checklist_domain::tickets::closing(category) {
                for id in &ids {
                    crate::retention_records::ticket_status_changed(db, p, id).await?;
                    crate::tickets::finish_terminal_transition(db, p, id, actor, events).await?;
                }
            }
            if affected.len() < 200 {
                break;
            }
        }
    }
    if protected_category(category) {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM checklist.statuses
            WHERE project_id=$1 AND category=$2 AND NOT retired",
        )
        .bind(p)
        .bind(category)
        .fetch_one(&mut *db)
        .await?;
        if count <= 1 {
            return Err(Fault::code("STATUS_REQUIRED"));
        }
    }
    let still_used: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.tickets WHERE project_id=$1 AND status_id=$2)",
    )
    .bind(p)
    .bind(status)
    .fetch_one(db)
    .await?;
    if still_used {
        return Err(Fault::code("STATUS_IN_USE"));
    }
    Ok(())
}
