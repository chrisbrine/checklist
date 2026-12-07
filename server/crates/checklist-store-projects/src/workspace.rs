//! The owner workspace consumes live machine authority without changing the
//! machine's existing project grant or the workspace grants of workers.

use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub struct Workspace {
    pub project_id: String,
    pub revision: i64,
    pub machine_id: String,
    pub machine_generation: i64,
    pub machine_grant_generation: i64,
    pub root_ref: Uuid,
    pub root_fingerprint: Vec<u8>,
    pub label: String,
}

pub async fn current(
    db: &mut PgConnection,
    project: &str,
    lock: bool,
) -> Result<Option<Workspace>, Error> {
    let read = include_str!("workspace.sql");
    let locked = concat!(include_str!("workspace.sql"), " FOR SHARE OF w,m,g,k");
    Ok(sqlx::query_as(if lock { locked } else { read })
        .bind([project])
        .fetch_optional(db)
        .await?)
}

/// Attach only display labels to already scoped owner project rows.
pub async fn add_labels(db: &mut PgConnection, rows: &mut [Value]) -> Result<(), Error> {
    let projects: Vec<_> = rows.iter().filter_map(|row| row["id"].as_str()).collect();
    let bindings: Vec<Workspace> = sqlx::query_as(include_str!("workspace.sql"))
        .bind(projects)
        .fetch_all(db)
        .await?;
    let labels: BTreeMap<_, _> = bindings
        .into_iter()
        .map(|binding| (binding.project_id, binding.label))
        .collect();
    for row in rows {
        if let Some(label) = row["id"].as_str().and_then(|id| labels.get(id)) {
            row["workspace_label"] = json!(label);
        }
    }
    Ok(())
}
