//! Indexed open-direction and required-dependency reads shared by checkpoints and `work_resume`.

use serde_json::{Value, json};
use sqlx::PgConnection;

/// Load unresolved owner directions on one ticket (indexed via `messages_task_idx`).
pub async fn load_open_directions(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Vec<Value>, sqlx::Error> {
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT m.id::text, m.kind, left(m.body, 500),
                to_char(m.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM checklist.messages m
         WHERE m.project_id=$1 AND m.task_id=$2
           AND m.origin='owner_verified' AND m.requires_action
           AND m.details->'retracted' IS DISTINCT FROM 'true'::jsonb
           AND NOT EXISTS (
               SELECT 1 FROM checklist.direction_dispositions d
               WHERE d.project_id=m.project_id AND d.task_id=m.task_id AND d.direction_id=m.id
           )
         ORDER BY m.created_at ASC, m.id ASC
         LIMIT 25",
    )
    .bind(project)
    .bind(task)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, kind, body, created_at)| {
            json!({"id": id, "kind": kind, "body": body, "excerpt": body, "created_at": created_at})
        })
        .collect())
}

/// Load authoritative required `depends_on` prerequisites distinct from resource waits.
pub async fn load_required_dependencies(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Vec<Value>, sqlx::Error> {
    let rows: Vec<(String, String, String, String, String, String)> = sqlx::query_as(
        "SELECT r.id::text, p.id::text, p.key, p.title, s.name, s.category
         FROM checklist.relations r
         JOIN checklist.tickets p ON p.project_id=r.project_id AND p.id=r.target_task_id
         JOIN checklist.statuses s ON s.project_id=p.project_id AND s.id=p.status_id
         WHERE r.project_id=$1 AND r.source_task_id=$2
           AND r.relation='depends_on' AND r.state='active' AND COALESCE(r.required,true)
           AND NOT p.purged
         ORDER BY p.key, p.id
         LIMIT 50",
    )
    .bind(project)
    .bind(task)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(rel_id, dep_id, key, title, status, category)| {
            json!({
                "relation_id": rel_id,
                "task_id": dep_id,
                "key": key,
                "title": title,
                "status": status,
                "status_category": category,
                "required": true,
                "satisfied": category == "done"
            })
        })
        .collect())
}

/// Load the most recent durable checkpoint record row for a ticket (`workflow_records`).
pub async fn load_latest_checkpoint_record(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Option<(String, String, Option<String>, Value)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id::text,
                to_char(created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                parent_id::text, details
         FROM checklist.workflow_records
         WHERE project_id=$1 AND family='checkpoint' AND task_id=$2
         ORDER BY created_at DESC, id DESC
         LIMIT 1",
    )
    .bind(project)
    .bind(task)
    .fetch_optional(db)
    .await
}

/// Merge non-null structured checkpoint fields onto `handler` and `prior_handler` in `task_context`.
pub async fn attach_checkpoint_summary(
    db: &mut PgConnection,
    project: &str,
    summary: &mut Value,
) -> Result<(), sqlx::Error> {
    let ids: Vec<String> = ["handler", "prior_handler"]
        .into_iter()
        .filter_map(|key| summary[key]["id"].as_str().map(str::to_owned))
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT id::text, jsonb_strip_nulls(jsonb_build_object(
            'waiting_for_resource', details->'waiting_for_resource',
            'next_step', details->'next_step',
            'next_responsible_role', details->'next_responsible_role',
            'remaining_steps', details->'remaining_steps',
            'open_issues', details->'open_issues',
            'waits', details->'waits',
            'evidence_refs', details->'evidence_refs',
            'handoff', details->'handoff'
         ))
         FROM checklist.attempts
         WHERE project_id=$1 AND id = ANY($2::text[])",
    )
    .bind(project)
    .bind(&ids)
    .fetch_all(&mut *db)
    .await?;
    for key in ["handler", "prior_handler"] {
        merge_summary_fields(&mut summary[key], &rows);
    }
    Ok(())
}

fn merge_summary_fields(target: &mut Value, rows: &[(String, Value)]) {
    let Some(id) = target["id"].as_str().map(str::to_owned) else {
        return;
    };
    let Some((_, extra)) = rows.iter().find(|(row_id, _)| row_id == &id) else {
        return;
    };
    if let (Some(dst), Some(src)) = (target.as_object_mut(), extra.as_object()) {
        for (field, value) in src {
            dst.insert(field.clone(), value.clone());
        }
    }
}
