mod retirement;
use super::{Actor, CommandResult, Fault, id, new_id, revision, string};
use checklist_domain::projects::{DEFAULT_STATUSES, protected_category, status_category};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use retirement::{RemapEffects, retire_status};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub async fn rows(db: &mut PgConnection, ids: &[&str], family: &str) -> Result<Vec<Value>, Error> {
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
    read_with_version(db, p, version).await
}

async fn read_with_version(db: &mut PgConnection, p: &str, version: i64) -> Result<Value, Error> {
    let statuses = rows(db, &[p], "status").await?;
    let tags = rows(db, &[p], "tag").await?;
    Ok(with_guards(
        json!({"statuses":statuses,"tags":tags,"revision":version}),
    ))
}

fn with_guards(mut data: Value) -> Value {
    let protected: Vec<_> = DEFAULT_STATUSES
        .iter()
        .map(|(_, category, _)| *category)
        .filter(|category| protected_category(category))
        .collect();
    data["preset"] = json!("production");
    data["guards"] = json!({"required_categories":protected,"category_change":"unused_only",
        "retirement_remap":"same_category"});
    data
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
    let saved = sqlx::query_scalar(
        "SELECT details || jsonb_build_object('created_at',created_at) FROM checklist.project_revisions
        WHERE project_id=$1 AND family='taxonomy_revision' AND version=$2",
    )
    .bind(p)
    .bind(version)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)?;
    Ok(with_guards(saved))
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
    let mut value = write_value(db, p, family, action, args, is_status).await?;
    let id = value["id"].as_str().ok_or(Error::Conflict)?.to_owned();
    let version = value["revision"].as_i64().ok_or(Error::Conflict)?;
    if action == "retire" {
        if is_status {
            retire_status(db, p, &id, &value, args, RemapEffects::new(actor, events)).await?;
        }
        value["retired"] = json!(true);
    } else {
        patch_value(&mut value, args, action, is_status)?;
    }

    save_value(db, p, &id, version, is_status, &value).await?;
    save_snapshot(db, p).await?;
    events.push(actor.event(
        p,
        (&id, family),
        &format!("{family}_updated"),
        version,
        json!({"origin":actor.origin()}),
    ));
    Ok(value)
}

async fn change_category(
    db: &mut PgConnection,
    project: &str,
    status: &str,
    current: &Value,
    args: &Value,
) -> Result<(), Fault> {
    let Some(next) = args["category"]
        .as_str()
        .filter(|next| current["category"] != *next)
    else {
        return Ok(());
    };
    if !status_category(next) || current["retired"] == true {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let previous = current["category"].as_str().ok_or(Error::Conflict)?;
    retirement::ensure_retirable(db, project, status, previous).await
}

async fn write_value(
    db: &mut PgConnection,
    p: &str,
    family: &str,
    action: &str,
    args: &Value,
    is_status: bool,
) -> Result<Value, Fault> {
    let value = if action == "create" {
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
        if is_status && action == "edit" {
            change_category(db, p, id, &row, args).await?;
        }
        row["revision"] = json!(version + 1);
        row
    };
    Ok(value)
}
fn patch_value(
    value: &mut Value,
    args: &Value,
    action: &str,
    is_status: bool,
) -> Result<(), Fault> {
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
        value["category"] = json!(category);
    }
    Ok(())
}
async fn save_value(
    db: &mut PgConnection,
    p: &str,
    id: &str,
    version: i64,
    is_status: bool,
    value: &Value,
) -> Result<(), Fault> {
    let retired = value["retired"] == true;
    let name = value["name"].as_str().ok_or(Error::Conflict)?;
    let order = value["sort_order"].as_i64().ok_or(Error::Conflict)?;
    let color = value["color"].as_str();
    if is_status {
        sqlx::query("INSERT INTO checklist.statuses(project_id,id,revision,name,category,color,sort_order,retired)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT (project_id,id) DO UPDATE SET
            revision=excluded.revision,name=excluded.name,category=excluded.category,color=excluded.color,sort_order=excluded.sort_order,
            retired=excluded.retired,updated_at=statement_timestamp()").bind(p).bind(id).bind(version)
            .bind(name).bind(value["category"].as_str()).bind(color).bind(order).bind(retired).execute(&mut *db).await?;
    } else {
        sqlx::query("INSERT INTO checklist.tags(project_id,id,revision,name,color,sort_order,retired)
            VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT (project_id,id) DO UPDATE SET
            revision=excluded.revision,name=excluded.name,color=excluded.color,sort_order=excluded.sort_order,
            retired=excluded.retired").bind(p).bind(id).bind(version).bind(name)
            .bind(color).bind(order).bind(retired).execute(&mut *db).await?;
    }
    Ok(())
}
async fn save_snapshot(db: &mut PgConnection, p: &str) -> Result<(), Fault> {
    let taxonomy: i64 = sqlx::query_scalar("UPDATE checklist.projects SET revision=revision+1,settings_revision=settings_revision+1,
        taxonomy_revision=taxonomy_revision+1,updated_at=statement_timestamp() WHERE id=$1 RETURNING taxonomy_revision::bigint")
        .bind(p).fetch_one(&mut *db).await?;
    let snapshot = read_with_version(db, p, taxonomy).await?;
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
    Ok(())
}
