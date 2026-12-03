use super::*;
pub async fn write(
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
        create_epic(db, p, &eid, args, actor, events).await?;
    } else {
        eid = id(args.get("group_id").unwrap_or(&args["epic_id"]))?.to_owned();
        edit_epic(db, p, &eid, args, actor, events).await?;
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

async fn create_epic(
    db: &mut PgConnection,
    p: &str,
    eid: &str,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<(), Fault> {
    let name = string(&args["name"], 200, false)?;
    let brief = brief(args)?.unwrap_or_default();
    let (prefix, mut number): (String, i64) =
        sqlx::query_as("SELECT key_prefix,next_epic_number FROM checklist.projects WHERE id=$1")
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
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name,created_at,updated_at,details)
            VALUES($1,$2,$3,1,$4,statement_timestamp(),statement_timestamp(),$5)",
    )
    .bind(p)
    .bind(eid)
    .bind(key)
    .bind(name)
    .bind(json!({"brief":brief,"description":brief}))
    .execute(&mut *db)
    .await?;
    events.push(actor.event(p, (eid, "epic"), "epic_created", 1, json!({})));
    Ok(())
}
async fn edit_epic(
    db: &mut PgConnection,
    p: &str,
    eid: &str,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<(), Fault> {
    let old = get(db, p, eid).await?;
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
        .bind(eid)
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
    .bind(eid)
    .bind(name)
    .bind(archived)
    .bind(patch)
    .execute(&mut *db)
    .await?;
    events.push(actor.event(p, (eid, "epic"), "group_edited", rev + 1, json!({})));
    Ok(())
}
