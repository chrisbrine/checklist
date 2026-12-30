mod detached;
mod document;
mod layout;

use detached::detached_rows;
use document::Document;
use layout::{JOINS, STANDARD};

use super::history;
use checklist_domain::project_transfer::project_history;
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub async fn capture(db: &mut PgConnection, project: &str, row: &Value) -> Result<Value, Fault> {
    let time: String = sqlx::query_scalar("SELECT to_jsonb(statement_timestamp()) #>> '{}'")
        .fetch_one(&mut *db)
        .await?;
    let mut project_record = record(
        row,
        &[
            "name",
            "key_prefix",
            "archived",
            "policy_revision",
            "taxonomy_revision",
            "settings_revision",
            "context_revision",
            "next_epic_number",
            "next_triage_number",
            "created_at",
            "updated_at",
        ],
    );
    project_record["project_id"] = json!(project);
    project_record["next_number"] = row["next_ticket_number"].clone();
    project_record["policy"]["agent_rule_changes"] = row["agent_rule_changes"].clone();
    let mut document = Document::new(project_history(project_record), time)?;

    capture_tickets(db, project, &mut document).await?;
    capture_groups(db, project, &mut document).await?;
    capture_standard(db, project, &mut document).await?;
    capture_associations(db, project, &mut document).await?;
    detached_rows(db, project, &mut document).await?;
    capture_events_and_history(db, project, &mut document).await?;
    document.finish()
}

async fn capture_tickets(
    db: &mut PgConnection,
    project: &str,
    document: &mut Document,
) -> Result<(), Fault> {
    let mut tickets = sqlx::query_scalar::<_,Value>(
        "SELECT to_jsonb(t)||jsonb_build_object('order',t.sort_order,'tag_ids',
           COALESCE((SELECT jsonb_agg(tag_id ORDER BY tag_id) FROM checklist.ticket_tags i
             WHERE (i.project_id,i.ticket_id)=(t.project_id,t.id)),'[]'::jsonb))
         FROM checklist.tickets t WHERE project_id=$1 AND NOT purged ORDER BY storage_order LIMIT 30001",
    )
    .bind(project).fetch(&mut *db);
    while let Some(row) = tickets.try_next().await? {
        document.row(
            "task",
            record(
                &row,
                &[
                    "key",
                    "epic_id",
                    "status_id",
                    "active_attempt_id",
                    "current_manifest_id",
                    "title",
                    "brief",
                    "kind",
                    "readiness",
                    "priority",
                    "order",
                    "assigned_session_id",
                    "assigned_owner",
                    "archived",
                    "trashed",
                    "created_at",
                    "updated_at",
                    "closed_at",
                    "tag_ids",
                ],
            ),
        )?;
    }
    drop(tickets);
    Ok(())
}

async fn capture_groups(
    db: &mut PgConnection,
    project: &str,
    document: &mut Document,
) -> Result<(), Fault> {
    let mut groups = sqlx::query_scalar::<_,Value>(
        "SELECT row FROM (
           SELECT storage_order,to_jsonb(e)||jsonb_build_object('kind','epic') AS row
             FROM checklist.epics e WHERE project_id=$1
           UNION ALL
           SELECT storage_order,to_jsonb(t)||jsonb_build_object('kind','triage','task_ids',
             COALESCE((SELECT jsonb_agg(task_id ORDER BY joined_at,m.id) FROM checklist.triage_memberships m
               WHERE (m.project_id,m.triage_id)=(t.project_id,t.id) AND exited_at IS NULL),'[]'::jsonb))
             FROM checklist.triages t WHERE project_id=$1
         ) grouped ORDER BY storage_order LIMIT 30001",
    )
    .bind(project).fetch(&mut *db);
    while let Some(row) = groups.try_next().await? {
        document.row(
            "group",
            record(
                &row,
                &[
                    "key",
                    "kind",
                    "name",
                    "archived",
                    "task_ids",
                    "created_at",
                    "updated_at",
                ],
            ),
        )?;
    }
    drop(groups);
    Ok(())
}

async fn capture_standard(
    db: &mut PgConnection,
    project: &str,
    document: &mut Document,
) -> Result<(), Fault> {
    for &(family, table, columns) in STANDARD {
        let sql = format!(
            "SELECT to_jsonb(r) FROM checklist.{table} r
             WHERE project_id=$1 ORDER BY id LIMIT 30001"
        );
        let mut rows = sqlx::query_scalar::<_, Value>(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(project)
            .fetch(&mut *db);
        while let Some(row) = rows.try_next().await? {
            let mut row = record(&row, columns);
            normalize_standard_row(family, &mut row)?;
            document.row(family, row)?;
        }
    }
    Ok(())
}

fn normalize_standard_row(family: &str, row: &mut Value) -> Result<(), Fault> {
    if family == "attachment" {
        hex_digest(row, "sha256");
        row["bytes_included"] = json!(false);
    }
    if family == "relation"
        && row["target_legacy_ref"].is_string()
        && row["target_task_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("unresolved:"))
    {
        row.as_object_mut()
            .ok_or(Error::Conflict)?
            .remove("target_task_id");
    }
    Ok(())
}

async fn capture_associations(
    db: &mut PgConnection,
    project: &str,
    document: &mut Document,
) -> Result<(), Fault> {
    for &(family, sql, columns) in JOINS {
        let mut rows = sqlx::query_scalar::<_, Value>(sql)
            .bind(project)
            .fetch(&mut *db);
        while let Some(row) = rows.try_next().await? {
            let mut row = record(&row, columns);
            normalize_association_row(family, &mut row);
            document.row(family, row)?;
        }
    }
    Ok(())
}

fn normalize_association_row(family: &str, row: &mut Value) {
    match family {
        "batch" => hex_digest(row, "digest"),
        "request" => hex_digest(row, "target_digest"),
        _ => {}
    }
}

async fn capture_events_and_history(
    db: &mut PgConnection,
    project: &str,
    document: &mut Document,
) -> Result<(), Fault> {
    let mut events = sqlx::query_scalar::<_, Value>(
        "SELECT jsonb_build_object('id',id,'entity_id',COALESCE(entity_id,''),
            'actor',actor,'kind',kind,'occurred_at',occurred_at,'data',payload)
         FROM checklist.events WHERE project_id=$1 ORDER BY seq LIMIT 30001",
    )
    .bind(project)
    .fetch(&mut *db);
    while let Some(event) = events.try_next().await? {
        document.row("events", event)?;
    }
    drop(events);
    for record in history::rows(db, project, None).await? {
        document.row("import_record", record)?;
    }
    Ok(())
}

fn record(row: &Value, columns: &[&str]) -> Value {
    let mut body = row["details"].as_object().cloned().unwrap_or_default();
    for &name in ["id", "project_id", "revision"].iter().chain(columns) {
        if let Some(value) = row.get(name).filter(|value| !value.is_null()) {
            body.insert(name.into(), value.clone());
        }
    }
    Value::Object(body)
}

fn hex_digest(row: &mut Value, field: &str) {
    if let Some(digest) = row[field].as_str().and_then(|s| s.strip_prefix("\\x")) {
        row[field] = json!(digest);
    }
}
