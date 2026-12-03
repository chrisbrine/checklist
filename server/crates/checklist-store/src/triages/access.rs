//! Transaction fragments. Callers supply the authenticated scope and own admission,
//! receipt encoding and publication through the shared project pipeline.

use super::{TriageWrite, WorkAttribution, commands, etag, projection};
use crate::{
    admission::TransactionWork,
    projects::{ReadError, ResourceView},
};
use serde_json::Value;
use sqlx::PgConnection;

/// Read a Triage projection after authorizing the scoped project on this snapshot.
pub async fn list(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    binding: &Value,
) -> Result<ResourceView, ReadError> {
    let data = projection::list(db, project, args).await?;
    let etag = etag(binding, project, args, &data)?;
    Ok(ResourceView { data, etag })
}

/// Run a Triage command fragment in the caller's admitted transaction.
/// The assembled command pipeline uses the prepare/apply split to take project fences
/// before authority rows and to pass the protected ticket completion operation.
pub async fn command(
    db: &mut PgConnection,
    method: &str,
    project: &str,
    args: &Value,
    binding: &Value,
    attribution: WorkAttribution<'_>,
    command_id: &str,
) -> Result<TransactionWork<Value>, ReadError> {
    let discovered = commands::prepare(db, method, project, args).await?;
    let mut actor = attribution.actor();
    actor.command_id = command_id.to_owned();
    let mut work = TriageWrite {
        project,
        actor: &actor,
        events: Vec::new(),
    };
    let value = commands::apply(
        db, method, args, commands::ConditionScope::Fragment(binding), &mut work, &discovered, None,
    ).await?;
    let mut result = TransactionWork::new(value);
    result.events = work.events;
    Ok(result)
}
