use super::*;

const RETAINED: &str = concat!(
    include_str!("../../../../../checklist-store-owner-service/src/owner_inbox/workspace.sql"),
    "SELECT project,id,row->>'round_id' FROM drafts
     WHERE check_draft AND (project COLLATE \"C\",id COLLATE \"C\")>($3,$4)
       AND ($5='' OR strpos(casefold((row->>'title') COLLATE \"pg_unicode_fast\"),
         casefold($5 COLLATE \"pg_unicode_fast\"))>0)
     ORDER BY project COLLATE \"C\",id COLLATE \"C\" LIMIT 128",
);

pub(super) async fn retained(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    text: &str,
) -> Result<Value, Error> {
    let mut position = (String::new(), String::new());
    let mut ready = Vec::new();
    loop {
        let rows: Vec<(String, String, String)> = sqlx::query_as(RETAINED)
            .bind(&scope.ids)
            .bind("media")
            .bind(&position.0)
            .bind(&position.1)
            .bind(text)
            .fetch_all(&mut *db)
            .await?;
        if rows.is_empty() {
            break;
        }
        position = append(db, rows, scope.draft_readiness, &mut ready).await?;
    }
    Ok(Value::Array(ready))
}

async fn append(
    db: &mut PgConnection,
    rows: Vec<(String, String, String)>,
    evaluate: DraftReadiness,
    ready: &mut Vec<Value>,
) -> Result<(String, String), Error> {
    let mut position = (String::new(), String::new());
    for (project, item, round) in rows {
        if evaluate(db, &project, &round, &item).await? {
            ready.push(json!([&project, &item]));
        }
        position = (project, item);
    }
    Ok(position)
}
