use crate::Fault;
use checklist_store_projects::keys::{raw_str, resolve_live_task};
use serde_json::Value;
use sqlx::PgConnection;

impl From<checklist_store_projects::Fault> for Fault {
    fn from(error: checklist_store_projects::Fault) -> Self {
        match error {
            checklist_store_projects::Fault::Rule(code, details) => Self::Rule(code, details),
            checklist_store_projects::Fault::Store(error) => error.into(),
        }
    }
}

pub(super) async fn resolve_round_task(
    db: &mut PgConnection,
    project: &str,
    value: Option<&Value>,
) -> Result<Option<String>, Fault> {
    if let Some(value) = value {
        let raw = raw_str("task_id", value)?;
        return Ok(Some(resolve_live_task(db, project, "task_id", raw).await?));
    }
    Ok(None)
}
