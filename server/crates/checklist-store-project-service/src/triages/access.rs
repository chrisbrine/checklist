//! Transaction fragments. Callers supply the authenticated scope and own admission,
//! receipt encoding and publication through the shared project pipeline.

use super::{etag, projection};
use checklist_store_projects::{ReadError, ResourceView};
use serde_json::Value;
use sqlx::PgConnection;

/// Read a Triage projection after authorizing the scoped project on this snapshot.
pub async fn list(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    binding: &Value,
) -> Result<ResourceView, ReadError> {
    let resolved = checklist_store_projects::keys::resolve_args(db, project, args).await?;
    let data = projection::list(db, project, &resolved).await?;
    let etag = etag(binding, project, args, &data)?;
    Ok(ResourceView { data, etag })
}
