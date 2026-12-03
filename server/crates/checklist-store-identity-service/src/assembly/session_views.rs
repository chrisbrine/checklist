use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub async fn session_rows(
    db: &mut PgConnection,
    project: &str,
    task: Option<&str>,
) -> Result<Vec<Value>, ReadError> {
    if let Some(task) = task {
        checklist_store_tickets::raw(db, project, task).await?;
    }
    let sessions: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_strip_nulls(jsonb_build_object('id',s.id,'project_id',sp.project_id,
                'revision',s.revision,'label',s.details->>'label','provider',s.provider,
                'state',s.state,'last_seen',s.last_seen,
                'authorization_generation',s.authorization_generation::text))
             FROM checklist.session_projects sp JOIN checklist.sessions s ON s.id=sp.session_id
             WHERE sp.project_id=$1 AND ($2::text IS NULL OR EXISTS (
               SELECT FROM checklist.workflow_records w WHERE w.project_id=sp.project_id
                 AND w.task_id=$2 AND w.family='task_session' AND w.parent_id=s.id
                 AND w.state='linked' AND sp.status='active' AND s.state='active'
                 AND s.ended_at IS NULL AND sp.generation=s.authorization_generation
                 AND w.details->>'session_authorization_generation'=s.authorization_generation::text
             ) OR EXISTS (
               SELECT FROM checklist.attempts a WHERE a.project_id=sp.project_id AND a.task_id=$2
                 AND a.session_id=s.id AND a.authorization_generation=s.authorization_generation
             )) ORDER BY s.id LIMIT 2049",
    )
    .bind(project)
    .bind(task)
    .fetch_all(&mut *db)
    .await?;
    Ok(sessions)
}

pub fn session_projection(sessions: Vec<Value>) -> Result<Value, ReadError> {
    if sessions.len() > 2048 {
        return Err(ReadError::Rule("RESULT_TOO_LARGE", json!({})));
    }
    Ok(json!({"sessions":sessions}))
}
