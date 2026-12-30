use super::*;

async fn import_entry(
    db: &mut PgConnection,
    p: &str,
    family: &str,
    supplied: &Value,
    effects: &mut Effects<'_>,
) -> Result<Value, Fault> {
    let (key, mut data) = normalize(db, p, supplied, effects.actor).await?;
    if family == "relations" {
        relation(db, p, &key, supplied, &mut data, effects).await?;
    } else {
        alias(db, p, &key, supplied, &data).await?;
    }
    Ok(data)
}

pub(super) async fn apply(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    effects: &mut Effects<'_>,
) -> CommandResult {
    let proj = project(db, p).await?;
    let rev = proj["revision"].as_i64().ok_or(Error::Conflict)?;
    revision(args, rev)?;
    let mut lists = [Vec::new(), Vec::new()];
    for (family, result) in ["relations", "aliases"].into_iter().zip(lists.iter_mut()) {
        let Some(items) = args.get(family) else {
            continue;
        };
        for supplied in items
            .as_array()
            .filter(|items| items.len() <= 1000)
            .ok_or(Error::InvalidInput)?
        {
            result.push(import_entry(db, p, family, supplied, effects).await?);
        }
    }
    sqlx::query("UPDATE checklist.projects SET revision=revision+1,updated_at=statement_timestamp() WHERE id=$1")
        .bind(p).execute(&mut *db).await?;
    effects.events.push(effects.actor.event(
        p,
        (p, "project"),
        "relations_imported",
        rev + 1,
        json!({
            "relation_ids":lists[0].iter().map(|v| &v["id"]).collect::<Vec<_>>(),
            "alias_ids":lists[1].iter().map(|v| &v["id"]).collect::<Vec<_>>()
        }),
    ));
    Ok(json!({"relations":lists[0],"aliases":lists[1],
        "unresolved":lists[0].iter().filter(|v|v["state"]=="unresolved").collect::<Vec<_>>()}))
}

async fn normalize(
    db: &mut PgConnection,
    p: &str,
    supplied: &Value,
    actor: &Actor,
) -> Result<(String, Value), Fault> {
    let key = uuid::Uuid::parse_str(id(&supplied["id"])?)
        .map_err(|_| Fault::code("IDENTITY_CONFLICT"))?
        .to_string();
    if canonical_record_exists(db, &key).await? {
        return Err(Fault::code("IDENTITY_CONFLICT"));
    }
    let mut data = supplied.clone();
    data["id"] = json!(key);
    if data.get("created_at").is_none() {
        let created: String = sqlx::query_scalar("SELECT to_jsonb(statement_timestamp()) #>> '{}'")
            .fetch_one(&mut *db)
            .await?;
        data["created_at"] = json!(created);
    }
    for (k, v) in [
        ("project_id", json!(p)),
        (
            "revision",
            json!(supplied["revision"].as_i64().unwrap_or(1).max(1)),
        ),
        ("imported_by", json!(actor.principal)),
        ("import_origin", json!(actor.origin())),
    ] {
        data[k] = v;
    }
    if actor.proof.is_none() {
        (data["origin"], data["author"]) = (json!("agent"), json!(actor.principal));
    }
    Ok((key, data))
}
async fn relation(
    db: &mut PgConnection,
    p: &str,
    key: &str,
    supplied: &Value,
    data: &mut Value,
    effects: &mut Effects<'_>,
) -> Result<(), Fault> {
    let source = id(&supplied["source_task_id"])?;
    let task = raw(db, p, source).await?;
    let kind = string(&supplied["relation"], 40, false)?;
    let state = supplied["state"].as_str().unwrap_or("active");
    if !relation_kind(kind) || !matches!(state, "active" | "unresolved" | "removed") {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let (target_ref, state) = target(db, p, supplied, data, state).await?;
    validate(db, p, source, target_ref, kind, state).await?;
    let required = supplied
        .get("required")
        .map(|v| v.as_bool().ok_or(Error::InvalidInput))
        .transpose()?;
    data["state"] = json!(state);
    if state == "active" && kind == "duplicate_of" {
        duplicate(db, p, &task, target_ref, None, effects).await?;
        bump_revision(db, p, source).await?;
    }
    sqlx::query("INSERT INTO checklist.relations (project_id,id,revision,source_task_id,target_task_id,relation,required,state,created_at,details)
                    VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9::text::timestamptz,$10)")
                    .bind(p).bind(key).bind(data["revision"].as_i64()).bind(source).bind(target_ref).bind(kind).bind(required).bind(state)
                    .bind(data["created_at"].as_str()).bind(&*data).execute(&mut *db).await?;
    Ok(())
}
async fn target<'a>(
    db: &mut PgConnection,
    p: &str,
    supplied: &'a Value,
    data: &mut Value,
    mut state: &'a str,
) -> Result<(&'a str, &'a str), Fault> {
    use checklist_store_projects::keys::{check_ident, raw_str};
    let (field, target_ref) = if let Some(raw) = supplied.get("target_task_id") {
        ("target_task_id", raw_str("target_task_id", raw)?)
    } else if let Some(raw) = supplied["original_target_task_id"].as_str() {
        ("original_target_task_id", raw)
    } else if let Some(raw) = supplied["target_legacy_ref"].as_str() {
        ("target_legacy_ref", raw)
    } else {
        return Err(Error::InvalidInput.into());
    };
    check_ident(field, target_ref)?;
    let exists: Option<bool> =
        sqlx::query_scalar("SELECT bool_or(project_id=$1) FROM checklist.tickets WHERE id=$2")
            .bind(p)
            .bind(target_ref)
            .fetch_one(&mut *db)
            .await?;
    if exists == Some(false) {
        return Err(Fault::Rule("NOT_FOUND", json!({"field": field})));
    }
    if exists.is_none() {
        state = if state == "removed" {
            "removed"
        } else {
            "unresolved"
        };
        data["original_target_task_id"] = json!(target_ref);
        if data["target_legacy_ref"].is_null() {
            data["target_legacy_ref"] = json!(target_ref);
        }
        data.as_object_mut()
            .ok_or(Error::InvalidInput)?
            .remove("target_task_id");
    }
    Ok((target_ref, state))
}
async fn alias(
    db: &mut PgConnection,
    p: &str,
    key: &str,
    supplied: &Value,
    data: &Value,
) -> Result<(), Fault> {
    let task = id(&supplied["task_id"])?;
    raw(db, p, task).await?;
    if let Some(target) = supplied.get("target_task_id") {
        raw(db, p, id(target)?).await?;
    }
    let namespace = string(&supplied["namespace"], 200, false)?;
    let value = string(&supplied["alias"], 4000, false)?;
    let conflict: bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM checklist.workflow_records
                    WHERE project_id=$1 AND family='task_alias' AND details->>'namespace'=$2 AND details->>'alias'=$3 AND task_id<>$4)")
                    .bind(p).bind(namespace).bind(value).bind(task).fetch_one(&mut *db).await?;
    if conflict {
        return Err(Fault::code("ALIAS_CONFLICT"));
    }
    sqlx::query("INSERT INTO checklist.workflow_records (id,project_id,task_id,family,revision,state,created_at,details)
                    VALUES($1,$2,$3,'task_alias',$4,$5,$6::text::timestamptz,$7)")
                    .bind(key).bind(p).bind(task).bind(data["revision"].as_i64()).bind(data["state"].as_str())
                    .bind(data["created_at"].as_str()).bind(data).execute(&mut *db).await?;
    Ok(())
}
