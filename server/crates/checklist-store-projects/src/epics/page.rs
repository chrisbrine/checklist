use super::*;
use std::collections::HashMap;
pub async fn list(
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
    if let Some(catalog) = super::catalog::Filter::parse(args, state.owner)? {
        if key.is_some() || epic_id.is_some() {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let compact_limit = args["limit"].as_i64().unwrap_or(50);
        if !(1..=50).contains(&compact_limit) {
            return Err(Fault::code("INVALID_INPUT"));
        }
        return catalog
            .page(db, p, args["cursor"].as_str(), compact_limit, state)
            .await;
    }
    if let Some(epic_id) = epic_id {
        return exact(db, p, epic_id).await;
    }
    let binding = Digest::canonical(&(&state.binding, "epic_list", p, limit))?.to_string();
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let after = match args["cursor"].as_str() {
        Some(cursor) => open_page(cursor, &binding, now, state.key)?,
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
    require_unambiguous(&rows, key)?;
    let mut next = None;
    if rows.len() > limit as usize {
        let (last, _) = &rows[limit as usize - 1];
        next = Some(seal_page(*last, &binding, now, state.key)?);
    }
    let groups = project_many(db, p, rows, limit as usize).await?;
    let mut data = json!({"groups":groups});
    if let Some(cursor) = next {
        data["next_cursor"] = json!(cursor);
    }
    Ok(data)
}

async fn project_many(
    db: &mut PgConnection,
    p: &str,
    rows: Vec<(i64, Value)>,
    limit: usize,
) -> Result<Vec<Value>, Error> {
    let mut epics: Vec<Value> = rows.into_iter().take(limit).map(|(_, row)| row).collect();
    if epics.is_empty() {
        return Ok(epics);
    }
    let ids: Vec<String> = epics
        .iter()
        .map(|epic| Ok(epic["id"].as_str().ok_or(Error::Conflict)?.to_owned()))
        .collect::<Result<_, Error>>()?;
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT epic_id::text, member FROM (
            SELECT epic_id,
                jsonb_build_object('task_id',id,
                    'joined_at',COALESCE(details->>'epic_joined_at',created_at::text)) AS member,
                row_number() OVER (PARTITION BY epic_id ORDER BY storage_order) AS rn
            FROM checklist.tickets
            WHERE project_id=$1 AND epic_id=ANY($2::text[]) AND NOT purged
         ) ranked WHERE rn<=10001 ORDER BY epic_id, rn",
    )
    .bind(p)
    .bind(&ids)
    .fetch_all(db)
    .await?;
    let mut by_epic: HashMap<String, Vec<Value>> = HashMap::new();
    for (epic_id, member) in rows {
        let entry = by_epic.entry(epic_id).or_default();
        entry.push(member);
        if entry.len() > 10000 {
            return Err(Error::Conflict);
        }
    }
    for epic in &mut epics {
        let epic_id = epic["id"].as_str().ok_or(Error::Conflict)?;
        let members = by_epic.remove(epic_id).unwrap_or_default();
        epic["task_ids"] = json!(members.iter().map(|v| &v["task_id"]).collect::<Vec<_>>());
        epic["members"] = json!(members);
    }
    Ok(epics)
}

async fn exact(db: &mut PgConnection, project: &str, epic_id: &str) -> CommandResult {
    let groups = match get(db, project, epic_id).await {
        Ok(epic) => vec![projection(db, project, epic).await?],
        Err(Error::NotFound) => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    Ok(json!({"groups":groups}))
}

fn require_unambiguous(rows: &[(i64, Value)], key: Option<&str>) -> Result<(), Fault> {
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
    Ok(())
}
