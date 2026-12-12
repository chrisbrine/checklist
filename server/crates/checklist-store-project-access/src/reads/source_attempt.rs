use super::*;

pub(super) async fn project(
    db: &mut sqlx::PgConnection,
    project: &str,
    ticket: &mut Value,
) -> Result<(), Error> {
    let task = ticket["id"].as_str().ok_or(Error::Conflict)?;
    let attempt: Option<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',a.id,'project_id',a.project_id,
                    'workspace_id',w.id,'workspace_project_id',w.project_id)
         FROM checklist.tickets t
         JOIN checklist.attempts a ON a.project_id=t.project_id AND a.id=t.active_attempt_id
             AND a.task_id=t.id AND a.state='active' AND a.phase='implementation'
         JOIN checklist.workspace_grants w ON w.id=a.details->>'workspace_id' AND w.revoked_at IS NULL
         WHERE t.project_id=$1 AND t.id=$2",
    )
    .bind(project)
    .bind(task)
    .fetch_optional(db)
    .await?;
    ticket["source_attempt"] = attempt.unwrap_or(Value::Null);
    Ok(())
}
