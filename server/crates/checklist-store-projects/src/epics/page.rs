use super::*;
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
