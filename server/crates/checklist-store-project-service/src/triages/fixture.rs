//! Transaction fragments for fixtures of the Triage command pipeline.
use super::{TriageWrite, WorkAttribution, commands};
use checklist_store_admission::TransactionWork;
use checklist_store_projects::ReadError;
use serde_json::Value;
use sqlx::PgConnection;

/// Run a Triage command fragment in the caller's admitted transaction.
/// The assembled command pipeline uses the prepare/apply split to take project fences
/// before authority rows and to pass the protected ticket completion operation.
pub async fn command(
    db: &mut PgConnection,
    method: &str,
    project: &str,
    args: &Value,
    binding: &Value,
    (attribution, command_id): (WorkAttribution<'_>, &str),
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
        db,
        method,
        args,
        commands::ApplyContext {
            condition_scope: commands::ConditionScope::Fragment(binding),
            discovered: &discovered,
            complete: None,
        },
        &mut work,
    )
    .await?;
    let mut result = TransactionWork::new(value);
    result.events = work.events;
    Ok(result)
}
