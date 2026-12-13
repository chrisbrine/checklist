use super::*;

pub(super) async fn managed_attachment(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    attachment: &str,
) -> Result<Option<(Option<Vec<u8>>, Value)>, Fault> {
    Ok(sqlx::query_as(
        "SELECT sha256::bytea,details::jsonb FROM checklist.attachments
         WHERE project_id=$1 AND task_id=$2 AND id=$3 AND mode='managed' AND availability='available' FOR SHARE",
    ).bind(project).bind(task).bind(attachment).fetch_optional(db).await?)
}
