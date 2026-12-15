mod input_selection;
mod outcomes;
use super::*;

pub(super) async fn inputs(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    subject: &Subject<'_>,
    archives: &crate::review::Archives,
) -> Result<Value> {
    let triage = id(&args["triage_id"])?;
    let (group, members): (Value, Vec<String>) =
        sqlx::query_as(include_str!("projection/triage_members.sql"))
            .bind(project)
            .bind(triage)
            .fetch_optional(&mut *db)
            .await?
            .ok_or_else(|| Fault::code("NOT_FOUND"))?;
    let (tasks, not_ready) =
        input_selection::collect(db, project, &members, subject, archives).await?;
    Ok(json!({
        "triage_id": triage, "triage_key": group["key"], "triage_name": group["name"],
        "triage_revision": group["revision"], "phase": "review", "tasks": tasks, "not_ready": not_ready
    }))
}

pub(super) async fn read(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
) -> Result<Value> {
    match method {
        "batch_get" => {
            let batch = load(db, project, id(&args["batch_id"])?).await?;
            self::project(db, &batch).await
        }
        "batch_list" => {
            let triage = args.get("triage_id").map(id).transpose()?;
            let rows: Vec<Value> = sqlx::query_scalar(include_str!("projection/batch_list.sql"))
                .bind(project)
                .bind(triage)
                .fetch_all(&mut *db)
                .await?;
            Ok(json!({"batches": project_many(db, project, rows).await?}))
        }
        _ => Err(Fault::code("UNSUPPORTED_METHOD")),
    }
}

pub(super) async fn project(db: &mut PgConnection, batch: &Value) -> Result<Value> {
    let p = id(&batch["project_id"])?;
    Ok(project_many(db, p, vec![batch.clone()])
        .await?
        .pop()
        .ok_or(Error::Conflict)?)
}

pub(super) async fn outcomes(db: &mut PgConnection, batch: &Value) -> Result<Vec<Value>> {
    let p = id(&batch["project_id"])?;
    Ok(outcomes::many(db, p, std::slice::from_ref(batch))
        .await?
        .pop()
        .ok_or(Error::Conflict)?)
}

async fn project_many(
    db: &mut PgConnection,
    project: &str,
    mut batches: Vec<Value>,
) -> Result<Vec<Value>> {
    if batches.is_empty() {
        return Ok(batches);
    }
    let ids: Vec<String> = batches
        .iter()
        .map(|batch| Ok(id(&batch["id"])?.to_owned()))
        .collect::<Result<_>>()?;
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let all_outcomes = outcomes::many(db, project, &batches).await?;
    let meta: Vec<(String, Option<Value>, Option<Value>, bool)> =
        sqlx::query_as(include_str!("projection/batch_meta.sql"))
            .bind(project)
            .bind(&id_refs)
            .fetch_all(&mut *db)
            .await?;
    for ((batch, outcomes), (_, dispatch, disposition, history)) in
        batches.iter_mut().zip(all_outcomes).zip(meta)
    {
        batch["outcomes"] = json!(outcomes);
        batch["lifecycle"] = json!(if disposition.is_some() {
            "discarded"
        } else if dispatch.is_some() || history {
            "claimed"
        } else {
            "prepared"
        });
        batch["dispatch"] = dispatch.unwrap_or(Value::Null);
        batch["disposition"] = disposition.unwrap_or(Value::Null);
    }
    Ok(batches)
}
