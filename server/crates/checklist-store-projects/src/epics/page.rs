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
    let picker = args["projection"] == "summary_v1";
    if picker && (args.get("text").is_some() || args.get("archived").is_some()) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    if !picker && let Some(catalog) = super::catalog::Filter::parse(args, state.owner)? {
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
    let history = !picker || args["include_archived"] == true;
    page(db, p, args, state, (key, epic_id, limit), (picker, history)).await
}

async fn page(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    state: &ReadState<'_>,
    (key, epic_id, limit): (Option<&str>, Option<&str>, i64),
    (picker, history): (bool, bool),
) -> CommandResult {
    let binding = if picker {
        Digest::canonical(&(&state.binding, "epic-picker-v1", p, history, limit))?
    } else {
        Digest::canonical(&(&state.binding, "epic_list", p, limit))?
    }
    .to_string();
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let after = args["cursor"]
        .as_str()
        .map(|token| open_page(token, &binding, now, state.key))
        .transpose()?
        .unwrap_or(0);
    let rows: Vec<(i64, Value)> = sqlx::query_as(
        "SELECT e.storage_order, CASE WHEN $7 THEN
          jsonb_build_object('id',e.id,'key',e.key,'name',e.name,'revision',e.revision,'archived',e.archived,
            'member_count',(SELECT count(*) FROM checklist.tickets t WHERE t.project_id=e.project_id
            AND t.epic_id=e.id AND NOT t.purged))
         ELSE details || jsonb_strip_nulls(jsonb_build_object('id',id,'project_id',project_id,
            'key',key,'revision',revision,'name',name,'archived',archived,'kind','epic',
            'created_at',created_at,'updated_at',updated_at)) END
         FROM checklist.epics e WHERE project_id=$1 AND storage_order>$3
            AND ($2::text IS NULL OR upper(key)=upper($2)) AND ($5 OR NOT archived)
            AND ($6::text IS NULL OR id=$6) ORDER BY storage_order LIMIT $4",
    )
    .bind(p).bind(key).bind(after).bind(if key.is_some() { 201 } else { limit+1 })
    .bind(history).bind(epic_id).bind(picker).fetch_all(&mut *db).await?;
    require_unambiguous(&rows, key)?;
    let mut data = json!({});
    if rows.len() > limit as usize {
        data["next_cursor"] = json!(seal_page(
            rows[limit as usize - 1].0,
            &binding,
            now,
            state.key
        )?);
    }
    data["groups"] = Value::Array(if picker {
        data["project_id"] = json!(p);
        data["projection"] = json!("summary_v1");
        rows.into_iter()
            .take(limit as usize)
            .map(|(_, row)| row)
            .collect()
    } else {
        project_many(db, p, rows, limit as usize).await?
    });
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
